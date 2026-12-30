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
pub(crate) mod scrollbar;
pub(crate) mod search;
mod window;
pub use window::{CHANGED, DONE, OCR_UPDATED, PICK_DONE};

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
    shared.ocr.set_editor_active(false);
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

    fn lparam(x: i32, y: i32) -> LPARAM {
        LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize))
    }

    fn wheel_msg(message: u32, delta: i16) -> MSG {
        MSG {
            message,
            wParam: WPARAM((delta as u16 as usize) << 16),
            ..Default::default()
        }
    }

    fn mouse_msg(message: u32, x: i32, y: i32) -> MSG {
        MSG {
            message,
            lParam: lparam(x, y),
            ..Default::default()
        }
    }

    fn make_session(
        w: u32,
        h: u32,
        count: usize,
        dpi: u32,
    ) -> (crate::history::files::Temp, Session) {
        let dir = crate::history::files::Temp::new();
        let folder = Arc::new(Folder::open(&dir.0).unwrap());
        let shared = Arc::new(Shared::default());
        let loader = Loader::new(dir.0.clone(), HWND::default()).unwrap();
        let now = crate::history::files::utc_now();
        let keys: Vec<Key> = (0..count)
            .map(|i| Key {
                ticks: now - i as u64 * 600_000_000,
                width: w,
                height: h,
            })
            .collect();
        let mut view = View::default();
        view.grid.layout(
            crate::geometry::scaled(1040, dpi),
            crate::geometry::scaled(700, dpi),
            dpi,
        );
        view.grid.update(keys.clone());
        if let Some(&k) = keys.first() {
            let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
            for px in img.pixels_mut().as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            view.large = Some((k, Some(Arc::new(img))));
            view.docs.insert(k, editor::Loaded::default());
            view.editor = Some(Editor::new(k, Default::default()));
        }
        let session = Session {
            last_mark_delete: None,
            actions: Default::default(),
            hwnd: HWND::default(),
            folder,
            shared,
            view,
            loader,
            last: dir.0.clone(),
        };
        (dir, session)
    }

    #[test]
    fn wheel_routing_covers_list_fit_actual_shift_horizontal_and_small_deltas() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(2400, 3200, 32, 96);

        // List view: vertical wheel scrolls by dp(88) per notch; horizontal wheel does nothing.
        assert!(s.view.grid.max > 0);
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(s.view.grid.offset, 88);
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEHWHEEL, 120), false, false)
                .unwrap()
        );
        assert_eq!(s.view.grid.offset, 88);

        // Picture view at Fit: wheel does not scroll and no scrollbars exist.
        s.view.canvas = Some(Canvas::default());
        assert_eq!(s.view.scrollbars(), (None, None));
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEHWHEEL, 120), false, false)
                .unwrap()
        );

        // Picture view at 100% (tall and wide): vertical, Shift+wheel, WM_MOUSEHWHEEL, small deltas.
        s.view.canvas = Some(Canvas {
            actual: true,
            ..Default::default()
        });
        let area = s.view.canvas_area();
        let (ox0, oy0) = s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200);
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            (ox0, oy0 + 88)
        );
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, true)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            (ox0 + 88, oy0 + 88)
        );
        // Positive WM_MOUSEHWHEEL scrolls right; negative scrolls left.
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEHWHEEL, 120), false, false)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            (ox0 + 176, oy0 + 88)
        );
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEHWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            (ox0 + 88, oy0 + 88)
        );
        // 12 tiny touchpad deltas of -10 accumulate to exactly one +88 px step.
        let before = s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).1;
        for _ in 0..12 {
            let _ = s
                .route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -10), false, false)
                .unwrap();
        }
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).1,
            before + 88
        );

        // Wide-only picture: plain vertical wheel scrolls left/right.
        let (_dir2, mut wide) = make_session(2400, 400, 1, 96);
        wide.view.canvas = Some(Canvas {
            actual: true,
            ..Default::default()
        });
        let warea = wide.view.canvas_area();
        let (vbar, hbar) = wide.view.scrollbars();
        assert!(vbar.is_none() && hbar.is_some());
        let ox = wide
            .view
            .canvas
            .as_ref()
            .unwrap()
            .offset(warea, 2400, 400)
            .0;
        assert!(
            wide.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(
            wide.view
                .canvas
                .as_ref()
                .unwrap()
                .offset(warea, 2400, 400)
                .0,
            ox + 88
        );
    }

    #[test]
    fn scrollbar_drag_track_click_and_lost_capture_work_in_both_views() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(2400, 3200, 32, 96);

        // List view: track click pages down by one view, then thumb drag reaches bottom and stops on lost capture.
        let bar = s.view.scrollbars().0.unwrap();
        assert_eq!(s.view.grid.offset, 0);
        let track_pt = (bar.track.x + 4, bar.track.bottom() - 4);
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_LBUTTONDOWN, track_pt.0, track_pt.1),
                false,
                false
            )
            .unwrap()
        );
        assert_eq!(
            s.view.grid.offset,
            s.view.grid.viewport.h.min(s.view.grid.max)
        );

        let bar = s.view.scrollbars().0.unwrap();
        let thumb_pt = (bar.thumb_hit().x + 4, bar.thumb_hit().y + 4);
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_LBUTTONDOWN, thumb_pt.0, thumb_pt.1),
                false,
                false
            )
            .unwrap()
        );
        assert!(s.view.scroll_drag.is_some());
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_MOUSEMOVE, thumb_pt.0, bar.track.bottom() + 200),
                false,
                false
            )
            .unwrap()
        );
        assert_eq!(s.view.grid.offset, s.view.grid.max);
        // Focus loss / lost capture ends drag cleanly.
        assert!(
            s.route_with_mods(
                &MSG {
                    message: WM_KILLFOCUS,
                    ..Default::default()
                },
                false,
                false
            )
            .unwrap()
        );
        assert!(s.view.scroll_drag.is_none());
        assert_eq!(s.view.scroll_hover, None);
        // Moving over the bar after focus loss only re-hovers; it must not drag the offset.
        let _ = s
            .route_with_mods(
                &mouse_msg(WM_MOUSEMOVE, thumb_pt.0, bar.track.y),
                false,
                false,
            )
            .unwrap();
        assert_eq!(s.view.grid.offset, s.view.grid.max);

        // Picture view at 100%: drag vertical and horizontal thumbs to exact ends, and cancel_drag stops drag.
        s.view.canvas = Some(Canvas {
            actual: true,
            ..Default::default()
        });
        let area = s.view.canvas_area();
        let (mx, my) = Canvas::max_offset(area, 2400, 3200);
        let (vbar, hbar) = s.view.scrollbars();
        let (vbar, hbar) = (vbar.unwrap(), hbar.unwrap());

        let vt = vbar.thumb_hit();
        assert!(
            s.route_with_mods(&mouse_msg(WM_LBUTTONDOWN, vt.x + 4, vt.y + 4), false, false)
                .unwrap()
        );
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_MOUSEMOVE, vt.x + 4, vbar.track.y - 50),
                false,
                false
            )
            .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).1,
            0
        );
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_LBUTTONUP, vt.x + 4, vbar.track.y),
                false,
                false
            )
            .unwrap()
        );
        assert!(s.view.scroll_drag.is_none());

        let ht = hbar.thumb_hit();
        assert!(
            s.route_with_mods(&mouse_msg(WM_LBUTTONDOWN, ht.x + 4, ht.y + 4), false, false)
                .unwrap()
        );
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_MOUSEMOVE, hbar.track.right() + 50, ht.y + 4),
                false,
                false
            )
            .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).0,
            mx
        );
        assert!(s.view.cancel_drag());
        assert!(s.view.scroll_drag.is_none());
        // Track click below vertical thumb pages down by one view.
        let vbar2 = s.view.scrollbars().0.unwrap();
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_LBUTTONDOWN, vbar2.track.x + 4, vbar2.track.bottom() - 4),
                false,
                false
            )
            .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).1,
            area.h.min(my)
        );
    }

    #[test]
    fn scrollbar_press_never_starts_editor_tool_and_wheel_keeps_marks_aligned() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(2400, 3200, 1, 96);
        s.view.canvas = Some(Canvas {
            actual: true,
            ..Default::default()
        });
        let area = s.view.canvas_area();
        let mark_doc_pt = (1000, 1200);
        if let Some(e) = &mut s.view.editor {
            e.changes.apply(editor::Doc(vec![editor::Mark::new(
                Tool::Box,
                mark_doc_pt,
                (1120, 1280),
                e.style,
            )]));
        }

        // With each drawing/crop tool active, pressing or double-clicking a bar never starts a tool or draft.
        for tool in [Tool::Arrow, Tool::Box, Tool::Crop, Tool::Blur, Tool::Text] {
            if let Some(e) = &mut s.view.editor {
                e.choose(tool);
            }
            let vbar = s.view.scrollbars().0.unwrap();
            let pt = (vbar.thumb_hit().x + 4, vbar.thumb_hit().y + 4);
            assert!(
                s.route_with_mods(&mouse_msg(WM_LBUTTONDOWN, pt.0, pt.1), false, false)
                    .unwrap()
            );
            assert!(s.view.scroll_drag.is_some());
            let e = s.view.editor.as_ref().unwrap();
            assert!(!e.dragging() && e.draft.is_none() && !e.pick_requested);
            assert!(
                s.route_with_mods(&mouse_msg(WM_LBUTTONUP, pt.0, pt.1), false, false)
                    .unwrap()
            );
            // Double-click on bar never toggles Fit/100% or applies crop.
            assert!(
                s.route_with_mods(&mouse_msg(WM_LBUTTONDBLCLK, pt.0, pt.1), false, false)
                    .unwrap()
            );
            assert!(s.view.canvas.as_ref().unwrap().actual);
            assert!(
                s.route_with_mods(&mouse_msg(WM_LBUTTONUP, pt.0, pt.1), false, false)
                    .unwrap()
            );

            // Cursor stays Arrow when an editor tool is active.
            assert_eq!(
                s.view.cursor_at((area.x + 120, area.y + 120)),
                CursorKind::Arrow
            );
        }

        // Wheel works with active tool, preserves mark image coordinates, and shifts screen projection by scroll.
        s.view.editor.as_mut().unwrap().choose(Tool::Box);
        let before_screen = s
            .view
            .editor
            .as_ref()
            .unwrap()
            .map(s.view.canvas.as_ref().unwrap(), area)
            .screen(mark_doc_pt);
        assert!(
            s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        let after_screen = s
            .view
            .editor
            .as_ref()
            .unwrap()
            .map(s.view.canvas.as_ref().unwrap(), area)
            .screen(mark_doc_pt);
        assert_eq!(after_screen, (before_screen.0, before_screen.1 - 88));
        assert_eq!(
            s.view.editor.as_ref().unwrap().changes.doc.0[0].a,
            mark_doc_pt
        );

        // Wheel is blocked while an editor popup or color panel is open, or during an active tool drag.
        let pos_before = s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200);
        s.view.editor.as_mut().unwrap().popup = true;
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            pos_before
        );
        s.view.editor.as_mut().unwrap().popup = false;

        s.view.editor.as_mut().unwrap().color_panel =
            Some(picker::ColorPanel::new([10, 20, 30], true));
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        s.view.editor.as_mut().unwrap().color_panel = None;

        // Start a Box tool drag inside the picture: wheel must not scroll during the drag.
        assert!(
            s.route_with_mods(
                &mouse_msg(WM_LBUTTONDOWN, area.x + 80, area.y + 80),
                false,
                false
            )
            .unwrap()
        );
        assert!(s.view.editor.as_ref().unwrap().dragging());
        assert!(
            !s.route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -120), false, false)
                .unwrap()
        );
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200),
            pos_before
        );
        s.view.cancel_drag();

        // Cursor in Select tool: Hand over empty pannable picture, Arrow over scrollbar and header buttons.
        s.view.editor.as_mut().unwrap().choose(Tool::Select);
        assert_eq!(
            s.view.cursor_at((area.x + 80, area.y + 80)),
            CursorKind::Hand
        );
        let vbar = s.view.scrollbars().0.unwrap();
        assert_eq!(
            s.view.cursor_at((vbar.track.x + 4, vbar.track.y + 10)),
            CursorKind::Arrow
        );
        let (_, back_r) = s
            .view
            .grid
            .buttons(true)
            .into_iter()
            .find(|(a, _)| *a == Action::Back)
            .unwrap();
        assert_eq!(
            s.view.cursor_at((back_r.x + 4, back_r.y + 4)),
            CursorKind::Arrow
        );
    }

    #[test]
    fn picture_edges_stay_outside_bars_and_last_pixel_reaches_editor_tool() {
        let _status = crate::update::set_status_for_test(Default::default());
        for dpi in [96u32, 120, 144, 168, 192] {
            for (win_w, win_h) in [(600, 420), (1040, 700)] {
                let (_dir, mut s) = make_session(2400, 3200, 1, dpi);
                s.view.grid.layout(
                    crate::geometry::scaled(win_w, dpi),
                    crate::geometry::scaled(win_h, dpi),
                    dpi,
                );
                s.view.canvas = Some(Canvas {
                    actual: true,
                    ..Default::default()
                });
                let area = s.view.canvas_area();
                let (mx, my) = Canvas::max_offset(area, 2400, 3200);
                for offset in [(0, 0), (mx, my)] {
                    s.view
                        .canvas
                        .as_mut()
                        .unwrap()
                        .set_offset(area, 2400, 3200, offset);
                    let (vbar, hbar) = s.view.scrollbars();
                    let (vbar, hbar) = (vbar.unwrap(), hbar.unwrap());
                    // Both bar tracks and active visuals must lie strictly outside canvas_area.
                    for bar in [vbar, hbar] {
                        let active = bar.thumb_visual(true, dpi);
                        for rect in [bar.track, active] {
                            let overlaps = rect.x < area.right()
                                && area.x < rect.right()
                                && rect.y < area.bottom()
                                && area.y < rect.bottom();
                            assert!(
                                !overlaps,
                                "bar rect {rect:?} overlaps canvas_area {area:?} at dpi={dpi} {win_w}x{win_h}"
                            );
                        }
                    }
                    // Last visible row and column of the picture are outside both bar hit areas.
                    let last_pt = (area.right() - 1, area.bottom() - 1);
                    assert!(s.view.scrollbar_at(last_pt).is_none());
                }

                // At the bottom-right scroll end, a press on the last picture pixel starts the Box tool.
                s.view
                    .canvas
                    .as_mut()
                    .unwrap()
                    .set_offset(area, 2400, 3200, (mx, my));
                s.view.editor.as_mut().unwrap().choose(Tool::Box);
                let last_pt = (area.right() - 1, area.bottom() - 1);
                assert!(
                    s.route_with_mods(
                        &mouse_msg(WM_LBUTTONDOWN, last_pt.0, last_pt.1),
                        false,
                        false
                    )
                    .unwrap()
                );
                assert!(s.view.scroll_drag.is_none());
                assert!(
                    s.view.editor.as_ref().unwrap().dragging(),
                    "last picture pixel click must reach Box tool at dpi={dpi} {win_w}x{win_h}"
                );
                s.view.cancel_drag();

                // Gutter bars must stay inside the viewport, disjoint from footer buttons, and accept double-clicks.
                let (vbar, hbar) = s.view.scrollbars();
                let (vbar, hbar) = (vbar.unwrap(), hbar.unwrap());
                assert!(vbar.track.right() <= s.view.grid.viewport.right());
                for (_, btn) in s.view.grid.buttons(true) {
                    let overlaps_h = hbar.track.x < btn.right()
                        && btn.x < hbar.track.right()
                        && hbar.track.y < btn.bottom()
                        && btn.y < hbar.track.bottom();
                    assert!(!overlaps_h, "horizontal bar overlaps button {btn:?}");
                }
                s.view
                    .canvas
                    .as_mut()
                    .unwrap()
                    .set_offset(area, 2400, 3200, (0, 0));
                let vbar_top = s.view.scrollbars().0.unwrap();
                let track_pt = (vbar_top.track.x + 2, vbar_top.track.bottom() - 2);
                assert!(
                    s.route_with_mods(
                        &mouse_msg(WM_LBUTTONDBLCLK, track_pt.0, track_pt.1),
                        false,
                        false
                    )
                    .unwrap(),
                    "double-click on gutter bar must page scroll"
                );
                assert_eq!(
                    s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).1,
                    area.h.min(my)
                );
            }
        }
    }

    #[test]
    fn mixed_shift_wheel_and_horizontal_wheel_accumulate_consistently() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(2400, 3200, 1, 96);
        s.view.canvas = Some(Canvas {
            actual: true,
            ..Default::default()
        });
        let area = s.view.canvas_area();
        let ox0 = s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).0;

        // Alternate 6 pairs of Shift+wheel (-10 -> right) and WM_MOUSEHWHEEL (+10 -> right).
        // Both scroll right and must accumulate to +88 px without losing sub-pixel remainders.
        for _ in 0..6 {
            let _ = s
                .route_with_mods(&wheel_msg(WM_MOUSEWHEEL, -10), false, true)
                .unwrap();
            let _ = s
                .route_with_mods(&wheel_msg(WM_MOUSEHWHEEL, 10), false, false)
                .unwrap();
        }
        assert_eq!(
            s.view.canvas.as_ref().unwrap().offset(area, 2400, 3200).0,
            ox0 + 88
        );
    }

    #[test]
    fn history_search_ctrl_f_filter_esc_match_rects_status_and_unavailable() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 3, 96);
        let keys: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        for &k in &keys {
            let _ = s.folder.save(k, &img, &codec, u64::MAX).unwrap();
        }
        // Attach synthetic OCR documents to keys[0] and keys[1]; leave keys[2] empty.
        let doc0 = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: "Monthly Invoice Total".into(),
            words: vec![
                OcrWord {
                    text_off: 0,
                    text_len: 7,
                    x: 20,
                    y: 20,
                    w: 90,
                    h: 22,
                },
                OcrWord {
                    text_off: 8,
                    text_len: 7,
                    x: 120,
                    y: 20,
                    w: 80,
                    h: 22,
                },
                OcrWord {
                    text_off: 16,
                    text_len: 5,
                    x: 210,
                    y: 20,
                    w: 60,
                    h: 22,
                },
            ],
        };
        let doc1 = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: "Invoice Archive Summary".into(),
            words: vec![OcrWord {
                text_off: 0,
                text_len: 7,
                x: 30,
                y: 40,
                w: 80,
                h: 22,
            }],
        };
        s.folder
            .write_ocr(keys[0], &encode(keys[0].ticks, &doc0).unwrap())
            .unwrap();
        s.folder
            .write_ocr(keys[1], &encode(keys[1].ticks, &doc1).unwrap())
            .unwrap();

        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.shared.ocr.set_progress(12, 340);
        s.view.search.all_keys = keys.clone();
        assert!(s.sync_ocr());
        assert!(s.view.grid.search_bar);
        assert_eq!(s.view.search.reading, Some((12, 340)));
        assert!(s.view.search.load_key_text(&s.folder, keys[0], None));
        assert!(s.view.search.load_key_text(&s.folder, keys[1], None));

        // Ctrl+F focuses search bar.
        assert!(s.key_with_shift(VK_F, true, false).unwrap());
        assert!(s.view.search.focused);

        // Typing "invoi tot" (case-insensitive substring, multi-word) filters to keys[0] only.
        for ch in "invoi tot".chars() {
            let msg = MSG {
                message: WM_CHAR,
                wParam: WPARAM(ch as usize),
                ..Default::default()
            };
            assert!(s.route_with_mods(&msg, false, false).unwrap());
        }
        assert_eq!(s.view.grid.items.len(), 1);
        assert_eq!(s.view.grid.key(), Some(keys[0]));

        // Paste replaces selected-all text cleanly.
        assert!(s.view.search.select_all());
        assert!(s.view.search.paste("INVOI"));
        s.apply_search_filter();
        assert_eq!(s.view.grid.items.len(), 2);

        // Picture view exposes stored word rects for matched query words.
        s.view.search.ensure_doc_loaded(&s.folder, keys[0]);
        let rects = s.view.search.match_rects(keys[0], None);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0], Area::new(120, 20, 80, 22));

        // First Esc empties query and restores all 3 captures without closing.
        assert!(s.key_with_shift(VK_ESCAPE, false, false).unwrap());
        assert!(s.view.search.query.is_empty());
        assert_eq!(s.view.grid.items.len(), 3);

        // Second Esc posts WM_CLOSE (drain from thread queue so it does not leak to other tests).
        assert!(s.key_with_shift(VK_ESCAPE, false, false).unwrap());
        let mut posted = MSG::default();
        assert!(unsafe {
            PeekMessageW(&mut posted, None, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool()
        });
        assert_eq!(posted.message, WM_CLOSE);

        // If OCR becomes unavailable (e.g., NoLanguage), sync_ocr hides the search bar cleanly.
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::NoLanguage);
        assert!(s.sync_ocr());
        assert!(!s.view.grid.search_bar);
        assert!(!s.view.search.enabled);
    }

    #[test]
    fn edits_hide_blurred_text_cropped_words_and_restore_on_reset() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        let key = s.view.grid.items[0].key;
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        s.folder.save(key, &img, &codec, u64::MAX).unwrap();

        // Three distinct words at non-overlapping positions.
        let ocr_doc = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: "SecretToken PublicNote EdgeWord".into(),
            words: vec![
                OcrWord {
                    x: 20,
                    y: 20,
                    w: 100,
                    h: 24,
                    text_off: 0,
                    text_len: 11,
                },
                OcrWord {
                    x: 160,
                    y: 20,
                    w: 100,
                    h: 24,
                    text_off: 12,
                    text_len: 10,
                },
                OcrWord {
                    x: 500,
                    y: 20,
                    w: 90,
                    h: 24,
                    text_off: 23,
                    text_len: 8,
                },
            ],
        };
        s.folder
            .write_ocr(key, &encode(key.ticks, &ocr_doc).unwrap())
            .unwrap();
        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.all_keys = vec![key];
        assert!(s.sync_ocr());
        assert!(s.view.search.load_key_text(&s.folder, key, None));
        s.view.search.ensure_doc_loaded(&s.folder, key);

        // 1. Blur AFTER read hides "SecretToken" from search AND match_rects immediately on persist.
        let style = editor::Style::default_for(key);
        let blur = editor::Mark::new(Tool::Blur, (15, 15), (125, 50), style);
        s.view
            .editor
            .as_mut()
            .unwrap()
            .changes
            .apply(editor::Doc(vec![blur.clone()]));
        s.persist().unwrap();

        s.view.search.set_query("secrettoken".into());
        assert!(
            s.view.search.filtered_keys().is_empty(),
            "blurred word must not match"
        );
        let edits = &s.view.editor.as_ref().unwrap().changes.doc;
        assert!(
            s.view.search.match_rects(key, Some(edits)).is_empty(),
            "highlight box must never be drawn over a blur"
        );

        s.view.search.set_query("publicnote".into());
        assert_eq!(s.view.search.filtered_keys(), vec![key]);
        assert_eq!(s.view.search.match_rects(key, Some(edits)).len(), 1);

        // 2. Opaque Tool::Text box hides underlying covered word "PublicNote".
        let mut text_mark = editor::Mark::new(Tool::Text, (155, 15), (270, 50), style);
        text_mark.text = "Note".into();
        s.view
            .editor
            .as_mut()
            .unwrap()
            .changes
            .apply(editor::Doc(vec![blur.clone(), text_mark]));
        s.persist().unwrap();
        let edits = &s.view.editor.as_ref().unwrap().changes.doc;
        s.view.search.set_query("publicnote".into());
        assert!(s.view.search.filtered_keys().is_empty());
        assert!(s.view.search.match_rects(key, Some(edits)).is_empty());

        // 3. Crop hides "EdgeWord" (outside or partially outside crop) while keeping inside word.
        let crop = editor::Mark::new(Tool::Crop, (0, 0), (540, 200), style);
        s.view
            .editor
            .as_mut()
            .unwrap()
            .changes
            .apply(editor::Doc(vec![crop]));
        s.persist().unwrap();
        let edits = &s.view.editor.as_ref().unwrap().changes.doc;
        // EdgeWord spans x=500..590 -> NOT fully inside crop (0..541) -> must be hidden.
        s.view.search.set_query("edgeword".into());
        assert!(s.view.search.filtered_keys().is_empty());
        assert!(s.view.search.match_rects(key, Some(edits)).is_empty());
        // PublicNote spans x=160..260 -> fully inside crop -> matched and highlighted.
        s.view.search.set_query("publicnote".into());
        assert_eq!(s.view.search.filtered_keys(), vec![key]);
        assert_eq!(s.view.search.match_rects(key, Some(edits)).len(), 1);

        // 4. Remove all edits (Reset) brings hidden words back immediately without reopening.
        s.action(Action::Reset).unwrap();
        s.persist().unwrap();
        let edits = &s.view.editor.as_ref().unwrap().changes.doc;
        assert!(edits.0.is_empty());
        for q in ["secrettoken", "publicnote", "edgeword"] {
            s.view.search.set_query(q.into());
            assert_eq!(
                s.view.search.filtered_keys(),
                vec![key],
                "reset must restore {q}"
            );
            assert_eq!(s.view.search.match_rects(key, Some(edits)).len(), 1);
        }

        // 5. Blur BEFORE read: save `.marks` to disk first, then run load_capture_entry -> hidden.
        editor::save(&s.folder, key, &editor::Doc(vec![blur]), None).unwrap();
        let entry = search::load_capture_entry(&s.folder, key, None).unwrap();
        assert!(
            !entry.text.contains("secrettoken"),
            "blur saved before OCR load must exclude hidden word: {:?}",
            entry.text
        );
        assert!(entry.text.contains("publicnote"));
    }

    #[test]
    fn click_on_empty_space_clears_search_focus_and_requests_repaint() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.all_keys = s.view.grid.items.iter().map(|i| i.key).collect();
        assert!(s.sync_ocr());
        assert!(s.key_with_shift(VK_F, true, false).unwrap());
        assert!(s.view.search.focused);

        // Click on empty background area (bottom-right of viewport where there is no card).
        let empty_pt = (
            s.view.grid.viewport.right() - 40,
            s.view.grid.viewport.bottom() - 40,
        );
        assert!(s.view.grid.hit(empty_pt).is_none());
        let repainted = s
            .route_with_mods(
                &mouse_msg(WM_LBUTTONDOWN, empty_pt.0, empty_pt.1),
                false,
                false,
            )
            .unwrap();
        assert!(
            !s.view.search.focused,
            "empty click must clear search focus"
        );
        assert!(
            repainted,
            "clearing search focus on empty click must return true so UI repaints"
        );
    }

    #[test]
    fn active_filter_does_not_block_open_pending_editor() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 2, 96);
        let keys: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        for &k in &keys {
            s.folder.save(k, &img, &codec, u64::MAX).unwrap();
        }
        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.all_keys = keys.clone();
        assert!(s.sync_ocr());

        // Set a query that matches nothing so grid is empty.
        s.view.search.set_query("nomatchanywhere".into());
        s.apply_search_filter();
        assert!(s.view.grid.items.is_empty());

        // Pending "open editor after capture" must clear filter and open keys[0].
        *s.shared.show.lock().unwrap() = Some(keys[0]);
        s.refresh().unwrap();
        assert!(s.view.search.query.is_empty());
        assert!(s.view.canvas.is_some());
        assert_eq!(s.view.grid.key(), Some(keys[0]));
    }

    #[test]
    fn search_off_to_on_with_open_window_restarts_index_loader() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        let key = s.view.grid.items[0].key;
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        s.folder.save(key, &img, &codec, u64::MAX).unwrap();
        let doc = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: "ReloadedToken".into(),
            words: vec![OcrWord {
                x: 10,
                y: 10,
                w: 80,
                h: 20,
                text_off: 0,
                text_len: 13,
            }],
        };
        s.folder
            .write_ocr(key, &encode(key.ticks, &doc).unwrap())
            .unwrap();
        s.view.search.all_keys = vec![key];

        // Start with search OFF.
        assert!(!s.view.search.enabled);
        assert!(s.actions.index_loader.is_none());

        // Toggle search ON while window is open -> sync_ocr spawns IndexLoader and loads sidecar.
        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        assert!(s.sync_ocr());
        assert!(s.actions.index_loader.is_some());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !s.view.search.texts.contains_key(&key) {
            let _ = s.sync_ocr();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            s.view.search.texts.get(&key).map(String::as_str),
            Some("reloadedtoken")
        );
    }

    #[test]
    fn status_labels_match_rects_cache_and_repeated_delete() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode, encode_failed};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 2, 96);
        let keys: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        for &k in &keys {
            s.folder.save(k, &img, &codec, u64::MAX).unwrap();
        }
        let partial_doc = OcrDocument {
            width: 640,
            height: 480,
            partial: true,
            failed: false,
            text: "PartialWord".into(),
            words: vec![OcrWord {
                x: 10,
                y: 10,
                w: 90,
                h: 20,
                text_off: 0,
                text_len: 11,
            }],
        };
        s.folder
            .write_ocr(keys[0], &encode(keys[0].ticks, &partial_doc).unwrap())
            .unwrap();
        s.folder
            .write_ocr(
                keys[1],
                &encode_failed(keys[1].ticks, keys[1].width, keys[1].height).unwrap(),
            )
            .unwrap();

        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.all_keys = keys.clone();
        assert!(s.sync_ocr());

        // Partial and failed picture status labels show even with an empty query.
        s.view.search.ensure_doc_loaded(&s.folder, keys[0]);
        assert_eq!(
            s.view.search.picture_status_label(keys[0]),
            Some("Text read in part")
        );
        s.view.search.ensure_doc_loaded(&s.folder, keys[1]);
        assert_eq!(
            s.view.search.picture_status_label(keys[1]),
            Some("Text not read")
        );

        // Highlight rectangle cache returns consistent results and invalidates on query/edit change.
        s.view.search.ensure_doc_loaded(&s.folder, keys[0]);
        s.view.search.set_query("partial".into());
        assert_eq!(s.view.search.match_rects(keys[0], None).len(), 1);
        assert_eq!(s.view.search.match_rects(keys[0], None).len(), 1);
        s.view.search.set_query("other".into());
        assert!(s.view.search.match_rects(keys[0], None).is_empty());

        // Repeated VK_DELETE works while search field is focused.
        s.view.search.focused = true;
        s.view.search.set_query("abcd".into());
        s.view.search.move_home();
        let rep_del = MSG {
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_DELETE.0 as usize),
            lParam: LPARAM(1 << 30), // previous key state = 1 (key repeat)
            ..Default::default()
        };
        assert!(s.route_with_mods(&rep_del, false, false).unwrap());
        assert_eq!(s.view.search.query, "bcd");
        assert!(s.route_with_mods(&rep_del, false, false).unwrap());
        assert_eq!(s.view.search.query, "cd");
    }

    #[test]
    fn open_picture_stays_selected_across_refresh_and_ocr_sync() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 2, 96);
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        let keys: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        for &k in &keys {
            s.folder.save(k, &img, &codec, u64::MAX).unwrap();
        }
        let k0 = keys[0];
        let k1 = keys[1];

        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.enabled = true;
        s.view.search.all_keys = vec![k0, k1];
        s.view.search.texts.insert(k0, "alphaword".into());
        s.view.search.texts.insert(k1, "alphaword".into());
        s.view.search.set_query("alpha".into());
        s.apply_search_filter();
        assert_eq!(s.view.grid.key(), Some(k0));

        // Open k0 in picture view.
        s.view.canvas = Some(Canvas::default());

        // Now k0 no longer matches the active query (e.g. after a blur edit or OCR update).
        s.view.search.texts.insert(k0, String::new());
        s.apply_search_filter();
        assert_eq!(
            s.view.grid.key(),
            Some(k0),
            "open picture must stay selected across apply_search_filter"
        );
        s.refresh().unwrap();
        assert_eq!(
            s.view.grid.key(),
            Some(k0),
            "open picture must stay selected across refresh"
        );

        // Once the user exits picture view (Back), k0 is filtered out leaving k1.
        s.action(Action::Back).unwrap();
        assert!(s.view.canvas.is_none());
        let remaining: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        assert_eq!(remaining, vec![k1]);
    }

    #[test]
    fn damaged_marks_and_unreadable_ocr_fail_closed() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        let key = s.view.grid.items[0].key;
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        s.folder.save(key, &img, &codec, u64::MAX).unwrap();

        let doc = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: "SecretToken VisibleWord".into(),
            words: vec![
                OcrWord {
                    x: 10,
                    y: 10,
                    w: 100,
                    h: 20,
                    text_off: 0,
                    text_len: 11,
                },
                OcrWord {
                    x: 130,
                    y: 10,
                    w: 100,
                    h: 20,
                    text_off: 12,
                    text_len: 11,
                },
            ],
        };
        s.folder
            .write_ocr(key, &encode(key.ticks, &doc).unwrap())
            .unwrap();

        // 1. Damaged `.marks` file on disk -> load_capture_entry MUST fail closed (empty text).
        std::fs::write(s.folder.marks_path(key), b"corrupt-marks-bytes").unwrap();
        let entry = search::load_capture_entry(&s.folder, key, None).unwrap();
        assert!(
            entry.text.is_empty(),
            "damaged .marks file must fail closed with empty search text"
        );

        // 2. Unreadable/missing `.ocr` during rebuild_key_with_edits clears stale cached text.
        std::fs::remove_file(s.folder.marks_path(key)).unwrap();
        s.view.search.enabled = true;
        s.view.search.all_keys = vec![key];
        assert!(s.view.search.load_key_text(&s.folder, key, None));
        assert!(
            s.view
                .search
                .texts
                .get(&key)
                .is_some_and(|t| t.contains("secrettoken"))
        );
        std::fs::write(s.folder.ocr_path(key), b"not-a-valid-ocr-sidecar").unwrap();
        s.view
            .search
            .rebuild_key_with_edits(&s.folder, key, &editor::Doc::default());
        assert_eq!(
            s.view.search.texts.get(&key).map(String::as_str),
            Some(""),
            "unreadable .ocr on rebuild must clear stale text to empty"
        );

        // 3. Unreadable `.ocr` on load_key_text also clears stale cached text.
        s.view.search.texts.insert(key, "stale".into());
        assert!(s.view.search.load_key_text(&s.folder, key, None));
        assert_eq!(
            s.view.search.texts.get(&key).map(String::as_str),
            Some(""),
            "unreadable .ocr on load_key_text must clear stale text to empty"
        );

        // 4. Damaged in-memory `view.docs` during `sync_ocr` fails closed even with valid `.ocr`.
        s.folder
            .write_ocr(key, &encode(key.ticks, &doc).unwrap())
            .unwrap();
        s.view.search.texts.insert(key, "stale".into());
        s.view.docs.insert(
            key,
            editor::Loaded {
                doc: editor::Doc::default(),
                damaged: true,
                ..Default::default()
            },
        );
        s.view.search.set_query("secret".into());
        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.shared.ocr.notify_indexed(key);
        assert!(s.sync_ocr());
        assert_eq!(
            s.view.search.texts.get(&key).map(String::as_str),
            Some(""),
            "damaged live edits must fail closed on sync_ocr"
        );
        assert!(s.view.search.filtered_keys().is_empty());
    }

    #[test]
    fn deleted_failed_capture_decrements_and_clears_unread_status() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 2, 96);
        let codec = crate::history::codec::Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        let keys: Vec<Key> = s.view.grid.items.iter().map(|i| i.key).collect();
        for &k in &keys {
            s.folder.save(k, &img, &codec, u64::MAX).unwrap();
        }
        let k0 = keys[0];
        let k1 = keys[1];

        s.shared.ocr.set_enabled(true);
        s.shared
            .ocr
            .set_availability(crate::history::ocr::OcrAvailability::Available);
        s.view.search.enabled = true;
        s.view.search.all_keys = vec![k0, k1];
        s.shared.ocr.record_failed_key(k0);
        s.shared.ocr.record_failed_key(k1);
        assert!(s.sync_ocr());
        assert_eq!(s.view.search.unread_errors, 2);
        assert_eq!(
            s.view.search.status_text().as_deref(),
            Some("Text not read for 2 captures")
        );

        // Delete k0 on disk (user or retention delete) -> refresh decrements count to 1.
        std::fs::remove_file(s.folder.path(k0, false)).unwrap();
        s.refresh().unwrap();
        assert_eq!(s.view.search.unread_errors, 1);
        assert_eq!(
            s.view.search.status_text().as_deref(),
            Some("Text not read for 1 capture")
        );

        // Delete k1 on disk -> refresh clears status line at 0.
        std::fs::remove_file(s.folder.path(k1, false)).unwrap();
        s.refresh().unwrap();
        assert_eq!(s.view.search.unread_errors, 0);
        assert_eq!(s.view.search.status_text(), None);
    }

    #[test]
    fn t7_make_permanent_enablement_dialog_text_and_in_memory_cache_and_search_reset() {
        use screenz_core::ocr::{OcrDocument, OcrWord, encode};

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        let key = s.view.grid.items[0].key;
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut img = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in img.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [40, 110, 200, 255];
        }
        let key = Key {
            ticks: key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &img, &codec, u64::MAX).unwrap();
        s.refresh().unwrap();

        // 1. M2 confirmation dialog text, title, buttons, and default button = Cancel.
        assert_eq!(actions::MAKE_PERMANENT_TITLE, "Make edits permanent?");
        assert_eq!(actions::MAKE_PERMANENT_CONFIRM_LABEL, "Make permanent");
        assert_eq!(actions::MAKE_PERMANENT_CANCEL_LABEL, "Cancel");
        assert_eq!(
            actions::MAKE_PERMANENT_DEFAULT_BUTTON,
            windows::Win32::UI::WindowsAndMessaging::IDCANCEL
        );
        let text_plain = actions::make_permanent_dialog_text(false);
        assert_eq!(
            text_plain,
            "Screenz replaces this capture with the edited picture and deletes the original picture, its preview, and its recognized text. You cannot undo this and you cannot change these edits later.\n\nNot changed: copies that you saved or shared before, and the clipboard."
        );
        let text_shared = actions::make_permanent_dialog_text(true);
        assert!(text_shared.starts_with(&text_plain));
        assert!(text_shared.ends_with(
            "\nThe shared link stays online. It shows the picture as it was when you shared it."
        ));
        let tmpl = actions::build_make_permanent_dialog_template(true);
        assert!(tmpl.len() >= 5, "DLGTEMPLATE header must be complete");
        let cdit = (tmpl[2] & 0xffff) as u16;
        assert_eq!(
            cdit, 3,
            "dialog template must declare 3 controls (message, confirm, cancel)"
        );
        let tmpl_u16: Vec<u16> = tmpl
            .iter()
            .flat_map(|&w| [(w & 0xffff) as u16, (w >> 16) as u16])
            .collect();
        let tmpl_str = String::from_utf16_lossy(&tmpl_u16);
        assert!(tmpl_str.contains("Make edits permanent?"));
        assert!(tmpl_str.contains("Make permanent"));
        assert!(tmpl_str.contains("Cancel"));

        // 2. M1 enablement states:
        //    Unedited -> disabled.
        assert!(!s.can_make_permanent(key));

        //    Saved blur + crop -> enabled.
        let doc = editor::Doc(vec![
            editor::Mark::new(
                editor::Tool::Blur,
                (16, 16),
                (72, 52),
                editor::Style::default_for(key),
            ),
            editor::Mark::new(
                editor::Tool::Crop,
                (10, 10),
                (130, 100),
                editor::Style::default_for(key),
            ),
        ]);
        let _marks = editor::save_returning_marks(&s.folder, key, &doc, Some(&img))
            .unwrap()
            .unwrap();
        s.view.docs.insert(
            key,
            editor::Loaded {
                doc: doc.clone(),
                thumbnail: None,
                damaged: false,
            },
        );
        assert!(s.can_make_permanent(key));

        //    Pending save -> disabled.
        s.view.saves.pending.insert(key, Instant::now());
        assert!(!s.can_make_permanent(key));
        s.view.saves.pending.remove(&key);
        assert!(s.can_make_permanent(key));

        //    Active permanent job -> disabled.
        let perm_guard = s.shared.permanent.begin(key.ticks).unwrap();
        assert!(!s.can_make_permanent(key));
        drop(perm_guard);
        assert!(s.can_make_permanent(key));

        //    Damaged marks -> disabled.
        s.view.docs.insert(
            key,
            editor::Loaded {
                doc: doc.clone(),
                thumbnail: None,
                damaged: true,
            },
        );
        assert!(!s.can_make_permanent(key));
        s.view.docs.insert(
            key,
            editor::Loaded {
                doc: doc.clone(),
                thumbnail: None,
                damaged: false,
            },
        );

        //    Active text draft -> disabled and action notifies "Finish the edit first".
        let mut ed = Editor::new(key, doc.clone());
        ed.changes.undo.push(editor::Doc::default());
        ed.draft = Some(editor::Mark::new(
            editor::Tool::Text,
            (10, 10),
            (120, 60),
            editor::Style::default_for(key),
        ));
        s.view.editor = Some(ed);
        s.view.canvas = Some(Canvas::default());
        assert!(!s.can_make_permanent(key));
        s.action(Action::MakePermanent).unwrap();
        assert_eq!(s.view.notice.map(|(m, _)| m), Some("Finish the edit first"));
        s.view.editor.as_mut().unwrap().draft = None;
        assert!(s.can_make_permanent(key));

        //    Dispatching Action::MakePermanent queues Command::MakePermanent(key).
        s.action(Action::MakePermanent).unwrap();
        assert!(matches!(
            s.actions.command.take(),
            Some(Command::MakePermanent(k)) if k == key
        ));

        // 3. Seed in-memory caches (thumbs, large, previous undo stack, and OCR search index
        //    containing SECRETWORD_T7), run real permanent edit, apply completion, and assert
        //    every old cache, bitmap, undo stack, and search word is dropped!
        let ocr_doc = OcrDocument {
            width: key.width,
            height: key.height,
            partial: false,
            failed: false,
            text: "SECRETWORD_T7".into(),
            words: vec![OcrWord {
                x: 20,
                y: 20,
                w: 40,
                h: 16,
                text_off: 0,
                text_len: 13,
            }],
        };
        s.folder
            .write_ocr(key, &encode(key.ticks, &ocr_doc).unwrap())
            .unwrap();
        s.view.search.enabled = true;
        s.view.search.texts.insert(key, "secretword_t7".into());
        s.view
            .search
            .statuses
            .insert(key, search::CaptureOcrStatus::Full);
        s.view.search.current_doc = Some((key, Some(ocr_doc)));
        s.view.thumbs.insert(key, Some(img.clone()));
        s.view.large = Some((key, Some(Arc::new(img.clone()))));
        s.view.previous.insert(
            key,
            editor::Changes {
                doc: doc.clone(),
                undo: vec![editor::Doc::default()],
                redo: Vec::new(),
            },
        );

        let outcome =
            crate::history::permanent::make_edits_permanent(&s.shared, &s.folder, key, None)
                .unwrap();
        let new_key = outcome.new_key();
        assert_ne!(new_key, key);

        s.apply_permanent_completed(outcome);

        // Old key is gone from every in-memory cache and search index.
        assert!(!s.view.thumbs.contains_key(&key));
        assert!(s.view.large.as_ref().is_none_or(|(k, _)| *k != key));
        assert!(!s.view.docs.contains_key(&key));
        assert!(!s.view.previous.contains_key(&key));
        assert!(!s.view.search.texts.contains_key(&key));
        assert!(!s.view.search.statuses.contains_key(&key));
        assert!(s.view.search.current_doc.is_none());
        // Searching for SECRETWORD_T7 finds zero captures.
        s.view.search.set_query("SECRETWORD_T7".into());
        assert!(s.view.search.filtered_keys().is_empty());

        // Selection and editor moved to new_key with empty edits and empty undo history.
        assert_eq!(s.view.grid.key(), Some(new_key));
        assert!(s.view.canvas.is_some());
        let ed_after = s.view.editor.as_ref().unwrap();
        assert_eq!(ed_after.key, new_key);
        assert!(ed_after.changes.doc.0.is_empty());
        assert!(ed_after.changes.undo.is_empty());
        assert!(ed_after.changes.redo.is_empty());
        // Cannot make permanent again because new capture has no edits.
        assert!(!s.can_make_permanent(new_key));
    }

    #[test]
    fn t_h_editor_blocked_until_finish_and_search_hides_pending_marker_ticks() {
        use screenz_core::{
            history_edits::PermanentPendingRecord,
            ocr::{OcrDocument, OcrWord, encode},
        };

        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(640, 480, 1, 96);
        let base_key = s.view.grid.items[0].key;
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut img = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in img.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [40, 110, 200, 255];
        }
        let key = s
            .folder
            .save(
                Key {
                    ticks: base_key.ticks,
                    width: 160,
                    height: 120,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        s.refresh().unwrap();

        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (72, 52),
            editor::Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, key, &doc, Some(&img))
            .unwrap()
            .unwrap();
        s.view.docs.insert(
            key,
            editor::Loaded {
                doc: doc.clone(),
                thumbnail: None,
                damaged: false,
            },
        );
        s.view.large = Some((key, Some(Arc::new(img.clone()))));
        s.view.canvas = Some(Canvas::default());
        let mut ed = Editor::new(key, doc.clone());
        ed.changes.undo.push(editor::Doc::default());
        s.view.editor = Some(ed);

        // 1. Simulate permanent job in flight (until FINISH clears permanent_in_flight):
        //    Ctrl+Z, Action::Reset, persist(), and advance_saves() accept NO mutation and drop pending saves.
        s.actions.permanent_in_flight = Some(key);
        s.view.saves.pending.insert(key, Instant::now());
        let _ = s.key(VK_Z, true).unwrap();
        assert_eq!(s.view.editor.as_ref().unwrap().changes.doc, doc);
        s.action(Action::Reset).unwrap();
        assert_eq!(s.view.editor.as_ref().unwrap().changes.doc, doc);
        s.persist().unwrap();
        assert!(!s.view.saves.pending.contains_key(&key));
        s.view.saves.pending.insert(key, Instant::now());
        let _ = s.advance_saves();
        assert!(!s.view.saves.pending.contains_key(&key));
        s.actions.permanent_in_flight = None;

        // 2. While permanent-pending marker exists (even if marks are already deleted while .ocr remains),
        //    search::load_capture_entry and ensure_doc_loaded return nothing for those ticks.
        let ocr_doc = OcrDocument {
            width: key.width,
            height: key.height,
            partial: false,
            failed: false,
            text: "HIDDEN_UNDER_BLUR_TOKEN".into(),
            words: vec![OcrWord {
                x: 20,
                y: 20,
                w: 40,
                h: 16,
                text_off: 0,
                text_len: 23,
            }],
        };
        s.folder
            .write_ocr(key, &encode(key.ticks, &ocr_doc).unwrap())
            .unwrap();
        let _ = s.folder.delete_path_permanently(&s.folder.marks_path(key));
        let rec = PermanentPendingRecord {
            old_key: key.core_key(),
            new_key: key.core_key(),
            part_name: None,
            new_len: 128,
            new_sha256: [0xaa; 32],
            needs_thumb: false,
            needs_agent_cleanup: false,
            needs_share_rebind: false,
        };
        s.folder
            .write_permanent_pending_create_new(key.ticks, &rec.encode())
            .unwrap();
        assert!(!s.can_make_permanent(key));
        assert!(search::load_capture_entry(&s.folder, key, None).is_none());
        s.view.search.enabled = true;
        s.view.search.ensure_doc_loaded(&s.folder, key);
        assert_eq!(s.view.search.current_doc, Some((key, None)));

        // 3. L4: only PERMANENT_COMPLETED_NOTICE may complete a stored window close;
        //    failure and pending-cleanup notices stay visible.
        assert!(window::completes_stored_close(
            crate::history::permanent::PERMANENT_COMPLETED_NOTICE
        ));
        assert!(!window::completes_stored_close(
            crate::history::permanent::PERMANENT_PENDING_CLEANUP_NOTICE
        ));
        assert!(!window::completes_stored_close(
            crate::history::permanent::PERMANENT_FAILED_UNCHANGED
        ));
        assert!(!window::completes_stored_close(
            crate::history::permanent::PERMANENT_FAILED_PENDING_CLEANUP
        ));
    }

    #[test]
    fn failed_permanent_job_preserves_blur_for_copy_save_share() {
        use std::os::windows::fs::OpenOptionsExt;

        let _status = crate::update::set_status_for_test(Default::default());
        let (dir, mut s) = make_session(160, 120, 1, 96);
        s.loader = Loader::with_shared(dir.0.clone(), HWND::default(), Some(Arc::clone(&s.shared)))
            .unwrap();
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();

        // Build a synthetic capture with high-contrast red/cyan stripes inside (20,20)-(80,60).
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for y in 0..120u32 {
            for x in 0..160u32 {
                let i = ((y * 160 + x) * 4) as usize;
                let px = if (20..80).contains(&x) && (20..60).contains(&y) {
                    if (x + y) % 2 == 0 {
                        [0, 0, 255, 255]
                    } else {
                        [255, 255, 0, 255]
                    }
                } else {
                    [40, 100, 180, 255]
                };
                orig.pixels_mut()[i..i + 4].copy_from_slice(&px);
            }
        }
        let key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &orig, &codec, u64::MAX).unwrap();
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (84, 64),
            editor::Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, key, &doc, Some(&orig))
            .unwrap()
            .unwrap();
        s.refresh().unwrap();
        let expected_path = dir.0.join("expected-blur.png");
        {
            let render = editor::render::Render::new(&orig, &doc).unwrap();
            let f = std::fs::File::create(&expected_path).unwrap();
            codec
                .write_edit(&f, crate::history::codec::Format::Png, &render)
                .unwrap();
        }
        let expected_blurred = codec
            .decode(&std::fs::read(&expected_path).unwrap(), false)
            .unwrap();

        // Lock the original without FILE_SHARE_DELETE so commit fails cleanly.
        let lock_orig = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(s.folder.path(key, false))
            .unwrap();

        // Start the job through the real start path and pause it mid-flight before commit.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let shared_spawn = Arc::clone(&s.shared);
        let shared_bg = Arc::clone(&s.shared);
        let folder_bg = Arc::clone(&s.folder);
        window::start_permanent_job_with_spawner(&mut s, key, |ptx| {
            shared_spawn.spawn("test permanent scenario a", move || {
                crate::history::permanent::set_before_commit_hook(Some(Box::new(move |_, _| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                })));
                let res = crate::history::permanent::make_edits_permanent(
                    &shared_bg, &folder_bg, key, None,
                );
                crate::history::permanent::set_before_commit_hook(None);
                match res {
                    Ok(outcome) => {
                        let _ = ptx.send(Ok(outcome));
                    }
                    Err(_) => {
                        let _ = ptx.send(Err(()));
                    }
                }
                let _ = done_tx.send(());
            })
        })
        .unwrap();

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("permanent worker must reach pre-commit pause");
        assert!(s.shared.permanent.is_active(key.ticks));

        let wait_receive = |s: &mut Session| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.view.receive(&s.loader) {
                assert!(Instant::now() < deadline, "timed out waiting for loader");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        // Request BOTH thumbnail and large picture while the permanent job is running.
        s.view.canvas = None;
        s.view.thumbs.clear();
        s.view.docs.clear();
        s.view.sync(&mut s.loader, &s.shared, &s.folder);
        wait_receive(&mut s);
        assert!(
            s.view.docs.get(&key).is_some_and(|d| d.damaged),
            "loader must return damaged read-only state while permanent job is active"
        );
        assert!(actions::Source::current(&s.view, &s.folder, key).is_err());

        s.view.canvas = Some(Canvas::default());
        s.view.large = None;
        s.view.docs.clear();
        s.view.sync(&mut s.loader, &s.shared, &s.folder);
        wait_receive(&mut s);
        assert!(
            s.view.docs.get(&key).is_some_and(|d| d.damaged),
            "large load must stay damaged read-only while permanent job is active"
        );
        assert!(actions::Source::current(&s.view, &s.folder, key).is_err());

        // Let the job fail at commit and run the real FINISH handler.
        release_tx.send(()).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("permanent worker must finish");
        drop(lock_orig);
        window::handle_permanent_finish(&mut s);
        wait_receive(&mut s);

        // Copy / Save as / Share source MUST produce the blurred picture (never unredacted pixels).
        let export_dir = crate::history::files::Temp::new();
        let export_path = export_dir.0.join("after-fail-export.png");
        let source = actions::Source::current(&s.view, &s.folder, key)
            .expect("after clean rollback and reload, edited source must be valid");
        actions::save(
            &s.folder,
            key,
            &export_path,
            crate::history::codec::Format::Png,
            source,
        )
        .unwrap();
        let exported = codec
            .decode(&std::fs::read(&export_path).unwrap(), false)
            .unwrap();
        assert_eq!(exported.pixels(), expected_blurred.pixels());
        let mut diffs_from_orig = 0usize;
        for y in 20..60u32 {
            for x in 20..80u32 {
                let i = ((y * 160 + x) * 4) as usize;
                if exported.pixels()[i..i + 4] != orig.pixels()[i..i + 4] {
                    diffs_from_orig += 1;
                }
            }
        }
        assert!(
            diffs_from_orig > 1000,
            "blurred region must not match unredacted original pixels"
        );
        // Copy path (without writing real clipboard) also renders cleanly using the edited source.
        let copy_source = actions::Source::current(&s.view, &s.folder, key).unwrap();
        let _pub_item = actions::copy(&s.folder, key, copy_source).unwrap();
    }

    #[test]
    fn editor_opened_during_failed_permanent_job_keeps_blur_on_new_mark() {
        use std::os::windows::fs::OpenOptionsExt;

        let _status = crate::update::set_status_for_test(Default::default());
        let (dir, mut s) = make_session(160, 120, 1, 96);
        s.loader = Loader::with_shared(dir.0.clone(), HWND::default(), Some(Arc::clone(&s.shared)))
            .unwrap();
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in orig.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [20, 80, 220, 255];
        }
        let key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &orig, &codec, u64::MAX).unwrap();
        let blur_mark = editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (72, 52),
            editor::Style::default_for(key),
        );
        let initial_doc = editor::Doc(vec![blur_mark.clone()]);
        let _ = editor::save_returning_marks(&s.folder, key, &initial_doc, Some(&orig))
            .unwrap()
            .unwrap();
        s.refresh().unwrap();

        let lock_orig = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(s.folder.path(key, false))
            .unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let shared_spawn = Arc::clone(&s.shared);
        let shared_bg = Arc::clone(&s.shared);
        let folder_bg = Arc::clone(&s.folder);
        window::start_permanent_job_with_spawner(&mut s, key, |ptx| {
            shared_spawn.spawn("test permanent scenario b", move || {
                crate::history::permanent::set_before_commit_hook(Some(Box::new(move |_, _| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                })));
                let res = crate::history::permanent::make_edits_permanent(
                    &shared_bg, &folder_bg, key, None,
                );
                crate::history::permanent::set_before_commit_hook(None);
                let _ = ptx.send(res.map_err(|_| ()));
                let _ = done_tx.send(());
            })
        })
        .unwrap();

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("permanent worker must reach pre-commit pause");

        let wait_receive = |s: &mut Session| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.view.receive(&s.loader) {
                assert!(Instant::now() < deadline, "timed out waiting for loader");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        // Open capture in editor while job is running.
        s.view.canvas = Some(Canvas::default());
        s.view.large = None;
        s.view.docs.clear();
        s.view.sync(&mut s.loader, &s.shared, &s.folder);
        wait_receive(&mut s);
        s.view.bind();
        assert!(s.view.docs[&key].damaged);
        assert_eq!(
            s.permanent_block_notice(key),
            Some("Making edits permanent…")
        );

        // Release worker -> commit fails -> FINISH reloads real edit state with blur intact.
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(lock_orig);
        window::handle_permanent_finish(&mut s);
        wait_receive(&mut s);
        s.view.bind();

        let ed = s
            .view
            .editor
            .as_mut()
            .expect("editor must rebind after reload");
        assert_eq!(
            ed.changes.doc, initial_doc,
            "reloaded editor must still hold blur"
        );

        // User adds a new Arrow mark and saves -> disk marks MUST still contain the blur!
        let arrow = editor::Mark::new(
            editor::Tool::Arrow,
            (90, 20),
            (140, 80),
            editor::Style::default_for(key),
        );
        ed.changes.doc.0.push(arrow.clone());
        s.persist().unwrap();
        let save_deadline = Instant::now() + Duration::from_secs(5);
        while s.view.saves.deadline().is_some() {
            assert!(
                Instant::now() < save_deadline,
                "timed out waiting for edit save"
            );
            s.advance_saves();
            std::thread::sleep(Duration::from_millis(10));
        }
        let disk = editor::load(&s.folder, key);
        assert!(!disk.damaged);
        assert_eq!(disk.doc.0.len(), 2);
        assert!(
            disk.doc.0.iter().any(|m| m.tool == editor::Tool::Blur),
            "blur mark must not be lost when saving a new mark after a failed permanent job"
        );
        assert!(disk.doc.0.iter().any(|m| m.tool == editor::Tool::Arrow));
    }

    #[test]
    fn pending_marker_after_failed_rollback_refuses_copy_save_share_and_shows_notice() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (dir, mut s) = make_session(160, 120, 1, 96);
        s.loader = Loader::with_shared(dir.0.clone(), HWND::default(), Some(Arc::clone(&s.shared)))
            .unwrap();
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in orig.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [30, 120, 210, 255];
        }
        let key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &orig, &codec, u64::MAX).unwrap();
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (72, 52),
            editor::Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, key, &doc, Some(&orig))
            .unwrap()
            .unwrap();
        // Write a real pending marker (no job running — simulates failed rollback leaving marker).
        let rec = screenz_core::history_edits::PermanentPendingRecord {
            old_key: key.core_key(),
            new_key: key.core_key(),
            part_name: Some(format!("{}.9999.1.part", key.name(false))),
            new_len: 128,
            new_sha256: [0xab; 32],
            needs_thumb: true,
            needs_agent_cleanup: true,
            needs_share_rebind: false,
        };
        s.folder
            .write_permanent_pending_create_new(key.ticks, &rec.encode())
            .unwrap();
        s.refresh().unwrap();

        // 1. Notice when only a marker blocks (no live job) is the pending-cleanup message.
        assert_eq!(
            s.permanent_block_notice(key),
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        );

        // 2. Before loader runs (grid view, docs cache empty): Copy / Save as / Share refuse!
        assert!(actions::Source::current(&s.view, &s.folder, key).is_err());
        assert!(actions::copy(&s.folder, key, actions::Source::default()).is_err());
        let export_dir = crate::history::files::Temp::new();
        let export_path = export_dir.0.join("must-not-exist.png");
        assert!(
            actions::save(
                &s.folder,
                key,
                &export_path,
                crate::history::codec::Format::Png,
                actions::Source::default(),
            )
            .is_err()
        );
        assert!(!export_path.exists());

        // 3. After loader loads the capture in editor view: damaged state blocks Copy / Save as / Share
        //    and activating an editor tool shows the pending-cleanup notice (not "Making edits permanent…").
        s.view.canvas = Some(Canvas::default());
        s.view.large = None;
        s.view.docs.clear();
        s.view.sync(&mut s.loader, &s.shared, &s.folder);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !s.view.receive(&s.loader) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        s.view.bind();
        assert!(s.view.docs[&key].damaged);
        assert!(actions::Source::current(&s.view, &s.folder, key).is_err());

        s.view.editor.as_mut().unwrap().focus =
            Some(editor::bar::Button::Tool(editor::Tool::Arrow));
        assert!(s.activate_focus().unwrap());
        assert_eq!(
            s.view.notice.map(|(text, _)| text),
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        );
    }

    #[test]
    fn permanent_spawn_error_clears_lock_and_delete_rebinds_share_first() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (_dir, mut s) = make_session(160, 120, 1, 96);
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in orig.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [40, 110, 200, 255];
        }
        let old_key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let old_key = s.folder.save(old_key, &orig, &codec, u64::MAX).unwrap();
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Crop,
            (10, 10),
            (110, 90),
            editor::Style::default_for(old_key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, old_key, &doc, Some(&orig))
            .unwrap()
            .unwrap();
        s.refresh().unwrap();

        // 1. Failing worker spawn clears permanent_rx and permanent_in_flight so editor is not stuck locked.
        let err = window::start_permanent_job_with_spawner(&mut s, old_key, |_ptx| {
            Err("simulated thread spawn failure".into())
        });
        assert!(err.is_err());
        assert!(s.actions.permanent_rx.is_none());
        assert!(s.actions.permanent_in_flight.is_none());
        assert!(!s.permanent_blocking_key(old_key));

        // 2. Delete with a pending .share rebind runs cleanup FIRST and returns the re-bound ShareRecord
        //    so the user is prompted about the shared link.
        let share_rec = crate::share::ShareRecord {
            id: "rebind-delete-id".into(),
            url: "https://example.invalid/s/rebind-delete".into(),
            image_key: "img/rebind.png".into(),
            html_key: Some("v/rebind.html".into()),
            endpoint: "https://example.invalid".into(),
            bucket: "test-bucket".into(),
            deleted: false,
        };
        share_rec.save(&s.folder, old_key).unwrap();
        let render = editor::render::Render::new(&orig, &doc).unwrap();
        let new_key = Key {
            ticks: old_key.ticks,
            width: render.region.w as u32,
            height: render.region.h as u32,
        };
        let (tp, mut tf) = s.folder.open_permanent_part(new_key).unwrap();
        codec
            .write_edit(&tf, crate::history::codec::Format::Png, &render)
            .unwrap();
        std::io::Seek::seek(&mut tf, std::io::SeekFrom::Start(0)).unwrap();
        let mut clean_png = Vec::new();
        std::io::Read::read_to_end(&mut tf, &mut clean_png).unwrap();
        drop(tf);
        s.folder.delete_path_permanently(&tp).unwrap();
        std::fs::write(s.folder.path(new_key, false), &clean_png).unwrap();
        s.folder
            .delete_path_permanently(&s.folder.path(old_key, false))
            .unwrap();
        let rec = screenz_core::history_edits::PermanentPendingRecord {
            old_key: old_key.core_key(),
            new_key: new_key.core_key(),
            part_name: None,
            new_len: clean_png.len() as u64,
            new_sha256: screenz_core::history_edits::sha256(&clean_png),
            needs_thumb: false,
            needs_agent_cleanup: false,
            needs_share_rebind: true,
        };
        s.folder
            .write_permanent_pending_create_new(old_key.ticks, &rec.encode())
            .unwrap();
        assert!(crate::share::ShareRecord::load(&s.folder, new_key).is_none());

        let found = window::prepare_delete_share_record(&s.shared, &s.folder, new_key)
            .expect("pending cleanup must succeed and return the re-bound share record");
        assert_eq!(found, Some(share_rec));
        assert!(!s.folder.has_permanent_pending(old_key.ticks));
    }

    #[test]
    fn recovery_outside_finish_clears_cached_damaged_state_on_refresh() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (dir, mut s) = make_session(160, 120, 1, 96);
        s.loader = Loader::with_shared(dir.0.clone(), HWND::default(), Some(Arc::clone(&s.shared)))
            .unwrap();
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in orig.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [30, 120, 210, 255];
        }
        let key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &orig, &codec, u64::MAX).unwrap();
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (72, 52),
            editor::Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, key, &doc, Some(&orig))
            .unwrap()
            .unwrap();
        let rec = screenz_core::history_edits::PermanentPendingRecord {
            old_key: key.core_key(),
            new_key: key.core_key(),
            part_name: Some(format!("{}.9999.1.part", key.name(false))),
            new_len: 128,
            new_sha256: [0xcd; 32],
            needs_thumb: true,
            needs_agent_cleanup: false,
            needs_share_rebind: false,
        };
        s.folder
            .write_permanent_pending_create_new(key.ticks, &rec.encode())
            .unwrap();
        s.refresh().unwrap();

        // Load thumbnail in grid while marker blocks -> caches damaged state in View.docs.
        s.view.canvas = None;
        s.view.thumbs.clear();
        s.view.docs.clear();
        s.view.sync(&mut s.loader, &s.shared, &s.folder);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !s.receive() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.view.docs[&key].damaged);
        assert_eq!(
            window::action_source_or_notice(&s, key).err(),
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        );

        // Recovery finishes outside job FINISH (for example policy maintenance or Delete->Cancel).
        s.shared.changed.store(false, Ordering::Release);
        assert_eq!(
            crate::history::permanent::recover_permanent_pending(&s.shared, &s.folder).unwrap(),
            1
        );
        assert!(
            s.shared.changed.load(Ordering::Acquire),
            "recovery must signal CHANGED to the open History window"
        );
        assert!(!s.folder.has_permanent_pending(key.ticks));

        // Window handles CHANGED via refresh() -> drops stale damaged cache and reloads real blur.
        s.refresh().unwrap();
        assert!(!s.view.docs.contains_key(&key));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !s.receive() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!s.view.docs[&key].damaged);
        assert_eq!(s.view.docs[&key].doc, doc);
        assert!(window::action_source_or_notice(&s, key).is_ok());
    }

    #[test]
    fn blocked_copy_save_share_and_editor_open_show_permanent_block_notice() {
        let _status = crate::update::set_status_for_test(Default::default());
        let (dir, mut s) = make_session(160, 120, 1, 96);
        s.loader = Loader::with_shared(dir.0.clone(), HWND::default(), Some(Arc::clone(&s.shared)))
            .unwrap();
        let codec = crate::history::codec::Codec::with_mode(
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
        .unwrap();
        let mut orig = Bgra8Image::new_zeroed(160, 120).unwrap();
        for p in orig.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [40, 110, 200, 255];
        }
        let key = Key {
            ticks: s.view.grid.items[0].key.ticks,
            width: 160,
            height: 120,
        };
        let key = s.folder.save(key, &orig, &codec, u64::MAX).unwrap();
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (72, 52),
            editor::Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&s.folder, key, &doc, Some(&orig))
            .unwrap()
            .unwrap();
        s.refresh().unwrap();

        let load_editor = |s: &mut Session| {
            s.view.canvas = Some(Canvas::default());
            s.view.large = None;
            s.view.docs.clear();
            s.view.notice = None;
            s.loader.invalidate();
            s.view.sync(&mut s.loader, &s.shared, &s.folder);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.receive() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        // 1. Active job -> Copy / Save as / Share and editor open show "Making edits permanent…".
        {
            let shared_guard = Arc::clone(&s.shared);
            let _guard = shared_guard.permanent.begin(key.ticks).unwrap();
            assert_eq!(
                window::action_source_or_notice(&s, key).err(),
                Some("Making edits permanent…")
            );
            load_editor(&mut s);
            assert_eq!(
                s.view.notice.map(|(t, _)| t),
                Some("Making edits permanent…")
            );
            assert_eq!(
                window::action_source_or_notice(&s, key).err(),
                Some("Making edits permanent…")
            );
        }

        // 2. Pending marker only -> Copy / Save as / Share and editor open show pending-cleanup notice.
        let rec = screenz_core::history_edits::PermanentPendingRecord {
            old_key: key.core_key(),
            new_key: key.core_key(),
            part_name: Some(format!("{}.9999.2.part", key.name(false))),
            new_len: 128,
            new_sha256: [0xef; 32],
            needs_thumb: true,
            needs_agent_cleanup: false,
            needs_share_rebind: false,
        };
        s.folder
            .write_permanent_pending_create_new(key.ticks, &rec.encode())
            .unwrap();
        load_editor(&mut s);
        assert_eq!(
            s.view.notice.map(|(t, _)| t),
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        );
        assert_eq!(
            window::action_source_or_notice(&s, key).err(),
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        );

        // 3. No marker and genuinely damaged marks -> keeps "Unreadable edits · original only" and "Action failed".
        s.folder
            .delete_path_permanently(&s.folder.permanent_pending_path(key.ticks))
            .unwrap();
        std::fs::write(s.folder.marks_path(key), b"corrupt-marks").unwrap();
        load_editor(&mut s);
        assert_eq!(
            s.view.notice.map(|(t, _)| t),
            Some("Unreadable edits · original only")
        );
        assert_eq!(
            window::action_source_or_notice(&s, key).err(),
            Some("Action failed")
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CursorKind {
    Arrow,
    Hand,
}

#[derive(Default)]
struct View {
    saves: saves::Saves,
    grid: Grid,
    search: search::SearchState,
    canvas: Option<Canvas>,
    scroll_hover: Option<scrollbar::Axis>,
    scroll_drag: Option<scrollbar::ScrollDrag>,
    wheel_rem: (i32, i32),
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
        let mut r = self.grid.canvas_viewport().inset(self.grid.dp(16));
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
    pub(super) fn canvas_size(&self) -> Option<(u32, u32)> {
        let img = self.full()?;
        Some(self.editor.as_ref().map_or_else(
            || (img.width(), img.height()),
            |e| {
                let r = e.region();
                (r.w as u32, r.h as u32)
            },
        ))
    }
    pub(super) fn scrollbars(&self) -> (Option<scrollbar::Bar>, Option<scrollbar::Bar>) {
        if let Some(canvas) = &self.canvas {
            if !canvas.actual {
                return (None, None);
            }
            let Some((w, h)) = self.canvas_size() else {
                return (None, None);
            };
            let area = self.canvas_area();
            let (mx, my) = Canvas::max_offset(area, w, h);
            let (ox, oy) = canvas.offset(area, w, h);
            // Place 100% view scrollbars in the 16 dp gutters outside canvas_area
            // so no picture edge pixels are covered and edge tool clicks stay unobstructed.
            let cvp = self.grid.canvas_viewport();
            let v_gutter = Area::new(
                area.right(),
                area.y,
                (cvp.right() - area.right()).max(0),
                area.h,
            );
            let footer_y = cvp.bottom() - self.grid.dp(52);
            let h_gutter = Area::new(
                area.x,
                area.bottom(),
                area.w,
                (footer_y - area.bottom()).max(0),
            );
            (
                scrollbar::Bar::vertical(v_gutter, area.h, my, oy, self.grid.dpi, false),
                scrollbar::Bar::horizontal(h_gutter, area.w, mx, ox, self.grid.dpi, false),
            )
        } else {
            (
                scrollbar::Bar::vertical(
                    self.grid.viewport,
                    self.grid.viewport.h,
                    self.grid.max,
                    self.grid.offset,
                    self.grid.dpi,
                    false,
                ),
                None,
            )
        }
    }
    fn scrollbar(&self, axis: scrollbar::Axis) -> Option<scrollbar::Bar> {
        let (v, h) = self.scrollbars();
        match axis {
            scrollbar::Axis::Vertical => v,
            scrollbar::Axis::Horizontal => h,
        }
    }
    fn scrollbar_at(&self, p: (i32, i32)) -> Option<scrollbar::Bar> {
        let (v, h) = self.scrollbars();
        v.filter(|b| b.track.contains(p))
            .or_else(|| h.filter(|b| b.track.contains(p)))
    }
    fn set_scroll_offset(&mut self, axis: scrollbar::Axis, offset: i32) -> bool {
        if self.canvas.is_none() {
            if axis != scrollbar::Axis::Vertical {
                return false;
            }
            let next = offset.clamp(0, self.grid.max);
            let changed = next != self.grid.offset;
            self.grid.offset = next;
            return changed;
        }
        let area = self.canvas_area();
        let Some((w, h)) = self.canvas_size() else {
            return false;
        };
        let Some(canvas) = &mut self.canvas else {
            return false;
        };
        let (ox, oy) = canvas.offset(area, w, h);
        match axis {
            scrollbar::Axis::Vertical => canvas.set_offset(area, w, h, (ox, offset)),
            scrollbar::Axis::Horizontal => canvas.set_offset(area, w, h, (offset, oy)),
        }
    }
    fn has_active_drag(&self) -> bool {
        self.scroll_drag.is_some()
            || self.canvas.as_ref().is_some_and(|c| c.drag.is_some())
            || self.editor.as_ref().is_some_and(|e| e.dragging())
    }
    fn reset_scroll_interaction(&mut self) {
        self.scroll_drag = None;
        self.scroll_hover = None;
        self.wheel_rem = (0, 0);
    }
    pub(super) fn cancel_drag(&mut self) -> bool {
        let mut changed = self.scroll_drag.take().is_some();
        changed |= self.scroll_hover.take().is_some();
        if let Some(canvas) = &mut self.canvas {
            changed |= canvas.drag.take().is_some();
        }
        if let Some(e) = &mut self.editor
            && e.dragging()
        {
            e.cancel_drag();
            changed = true;
        }
        changed
    }
    pub(super) fn cursor_at(&self, p: (i32, i32)) -> CursorKind {
        if self.scroll_drag.is_some() {
            return CursorKind::Arrow;
        }
        let Some(canvas) = &self.canvas else {
            return CursorKind::Arrow;
        };
        if canvas.drag.is_some() {
            return CursorKind::Hand;
        }
        if !canvas.actual || self.button_at(p).is_some() || self.scrollbar_at(p).is_some() {
            return CursorKind::Arrow;
        }
        if let Some(e) = &self.editor
            && (e.dragging()
                || e.typing
                || e.popup
                || e.color_panel.is_some()
                || e.tool != Tool::Select
                || Bar::new(&self.grid).hit(p, false).is_some())
        {
            return CursorKind::Arrow;
        }
        let area = self.canvas_area();
        if !area.contains(p) {
            return CursorKind::Arrow;
        }
        let Some((w, h)) = self.canvas_size() else {
            return CursorKind::Arrow;
        };
        if !canvas.can_pan(area, w, h) {
            return CursorKind::Arrow;
        }
        if let Some(e) = &self.editor
            && e.hits_interactive(e.map(canvas, area), p, self.grid.dp(7))
        {
            return CursorKind::Arrow;
        }
        CursorKind::Hand
    }
    fn unavailable(&self) -> bool {
        matches!(&self.large,Some((key,None)) if Some(*key)==self.grid.key())
    }
    fn sync(&mut self, loader: &mut Loader, shared: &Arc<Shared>, folder: &Folder) {
        let key = self.grid.key();
        self.bind();
        shared.ocr.set_editor_active(self.canvas.is_some());
        *shared.pinned.lock().unwrap_or_else(|e| e.into_inner()) = key;
        if let Some(key) = key
            && self.canvas.is_some()
        {
            shared.flat.clear_backfill_refusal(key);
            if self.large.as_ref().is_some_and(|(k, _)| *k != key) {
                self.large = None
            }
            if !folder.has_session(key)
                && !self.saves.pending.contains_key(&key)
                && self
                    .docs
                    .get(&key)
                    .is_some_and(|d| !d.damaged && !d.doc.0.is_empty())
                && !folder.flat_path(key).is_file()
                && !shared.flat.is_busy_for_key(key)
            {
                let img = self
                    .large
                    .as_ref()
                    .filter(|(k, _)| *k == key)
                    .and_then(|(_, i)| i.clone());
                let _ = shared.flat.enqueue_from_sync(shared, folder, key, img);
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
    #[cfg(test)]
    fn receive(&mut self, loader: &Loader) -> bool {
        self.receive_with_notice(loader, |_| None)
    }
    fn receive_with_notice(
        &mut self,
        loader: &Loader,
        block_notice: impl Fn(Key) -> Option<&'static str>,
    ) -> bool {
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
                                self.notify(
                                    block_notice(key).unwrap_or("Unreadable edits · original only"),
                                );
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
        self.reset_scroll_interaction();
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
    MakePermanent(Key),
    Pick,
}
#[derive(Default)]
struct Actions {
    command: Option<Command>,
    response: Option<std::sync::mpsc::Receiver<&'static str>>,
    permanent_rx: Option<
        std::sync::mpsc::Receiver<
            std::result::Result<crate::history::permanent::PermanentOutcome, ()>,
        >,
    >,
    permanent_in_flight: Option<Key>,
    pick_rx: Option<std::sync::mpsc::Receiver<picker::PickOutcome>>,
    index_loader: Option<search::IndexLoader>,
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
    pub(super) fn receive(&mut self) -> bool {
        let in_flight = self.actions.permanent_in_flight;
        let shared = &self.shared;
        let folder = &self.folder;
        self.view.receive_with_notice(&self.loader, |key| {
            if in_flight.is_some_and(|k| k.ticks == key.ticks)
                || shared.permanent.is_active(key.ticks)
            {
                Some("Making edits permanent…")
            } else if folder.has_permanent_pending(key.ticks) {
                Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
            } else {
                None
            }
        })
    }
    pub(super) fn permanent_block_notice(&self, key: Key) -> Option<&'static str> {
        if self
            .actions
            .permanent_in_flight
            .is_some_and(|k| k.ticks == key.ticks)
            || self.shared.permanent.is_active(key.ticks)
        {
            Some("Making edits permanent…")
        } else if self.folder.has_permanent_pending(key.ticks) {
            Some(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING)
        } else {
            None
        }
    }
    pub(super) fn permanent_blocking_key(&self, key: Key) -> bool {
        self.permanent_block_notice(key).is_some()
    }
    fn persist(&mut self) -> Result<()> {
        if let Some(message) = self.view.editor.as_mut().and_then(|e| e.warning.take()) {
            self.view.notify(message);
        }
        let Some(key) = self.view.editor.as_ref().map(|e| e.key) else {
            return Ok(());
        };
        if self.permanent_blocking_key(key) {
            self.view.saves.pending.remove(&key);
            return Ok(());
        }
        let v = &mut self.view;
        let Some(e) = v.editor.as_ref() else {
            return Ok(());
        };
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
        v.search.rebuild_key_with_edits(&self.folder, key, &doc);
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
    fn release_capture_if_idle(&self) {
        if !self.view.has_active_drag() && unsafe { GetCapture() } == self.hwnd {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }
    fn end_scroll_drag(&mut self, reset_interaction: bool) -> bool {
        let had_drag = self.view.scroll_drag.take().is_some();
        if reset_interaction {
            self.view.reset_scroll_interaction();
        }
        self.release_capture_if_idle();
        had_drag
    }
    fn move_by(&mut self, delta: isize) {
        self.view.move_by(delta);
        self.release_capture_if_idle();
    }
    fn apply_search_filter(&mut self) {
        let pinned = self
            .view
            .canvas
            .is_some()
            .then(|| self.view.grid.key())
            .flatten();
        let filtered = self.view.search.filtered_keys_preserving(pinned);
        self.view.grid.update(filtered);
        if self
            .view
            .scroll_drag
            .is_some_and(|d| self.view.scrollbar(d.axis).is_none())
        {
            self.end_scroll_drag(false);
        }
    }
    fn sync_ocr(&mut self) -> bool {
        let mut changed = false;
        let active = self.shared.ocr.search_active();
        let mut force_reload = false;
        if self.view.search.enabled != active {
            self.view.search.enabled = active;
            self.view.grid.search_bar = active;
            if !active {
                self.view.search.focused = false;
                self.view.search.clear();
                self.view.search.texts.clear();
                self.view.search.statuses.clear();
                self.view.search.current_doc = None;
                self.view.search.reading = None;
                self.view.search.battery_saver_paused = false;
                self.view.search.unread_errors = 0;
                self.actions.index_loader = None;
            } else {
                // Search toggled OFF -> ON while window is open: restart IndexLoader without
                // disturbing the OCR worker's live priority queue or reading progress.
                force_reload = true;
            }
            self.view.grid.layout(
                self.view.grid.viewport.w,
                self.view.grid.viewport.bottom(),
                self.view.grid.dpi.max(96),
            );
            self.apply_search_filter();
            changed = true;
        }
        let (done, total) = self.shared.ocr.progress();
        let next_reading = (active && total > 0 && done < total).then_some((done, total));
        let next_bs = active && self.shared.ocr.battery_saver_paused();
        let next_unread = if active {
            self.shared.ocr.unread_errors_in(&self.view.search.all_keys)
        } else {
            0
        };
        if self.view.search.reading != next_reading
            || self.view.search.battery_saver_paused != next_bs
            || self.view.search.unread_errors != next_unread
        {
            self.view.search.reading = next_reading;
            self.view.search.battery_saver_paused = next_bs;
            self.view.search.unread_errors = next_unread;
            changed = true;
        }
        let mut text_changed = false;
        if let Some(loader) = &self.actions.index_loader {
            while let Ok(batch) = loader.rx.try_recv() {
                for (key, entry) in batch {
                    if let Some(loaded) = self.view.docs.get(&key) {
                        if loaded.damaged {
                            // Fail closed when edits are damaged.
                            self.view.search.insert_entry(
                                key,
                                search::IndexEntry {
                                    text: String::new(),
                                    status: entry.status,
                                },
                            );
                        } else if !loaded.doc.0.is_empty() {
                            self.view
                                .search
                                .rebuild_key_with_edits(&self.folder, key, &loaded.doc);
                        } else {
                            self.view.search.insert_entry(key, entry);
                        }
                    } else {
                        self.view.search.insert_entry(key, entry);
                    }
                    text_changed = true;
                }
            }
        }
        let (reset, recent) = self.shared.ocr.take_updates();
        if reset || force_reload {
            self.view.search.texts.clear();
            self.view.search.statuses.clear();
            self.view.search.current_doc = None;
            self.view.search.invalidate_rects();
            self.actions.index_loader = None;
            if active
                && let Ok(loader) = search::IndexLoader::spawn(
                    self.folder.path_root().to_path_buf(),
                    self.view.search.all_keys.clone(),
                    self.hwnd,
                )
            {
                self.actions.index_loader = Some(loader);
            }
            text_changed = true;
        } else if active {
            for key in recent {
                if self.view.docs.get(&key).is_some_and(|d| d.damaged) {
                    // Fail closed when edits are damaged.
                    let had = self
                        .view
                        .search
                        .texts
                        .insert(key, String::new())
                        .is_some_and(|old| !old.is_empty());
                    self.view.search.invalidate_rects();
                    if had {
                        text_changed = true;
                    }
                    continue;
                }
                let live_edits = self.view.docs.get(&key).map(|d| &d.doc);
                if self
                    .view
                    .search
                    .load_key_text(&self.folder, key, live_edits)
                {
                    text_changed = true;
                }
            }
        }
        if text_changed && (self.view.search.has_query() || self.view.canvas.is_some()) {
            if self.view.search.has_query() {
                self.apply_search_filter();
            }
            changed = true;
        }
        changed
    }
    fn refresh(&mut self) -> Result<()> {
        self.shared.changed.store(false, Ordering::Release);
        self.view.shared_keys.clear();
        let prev_key = self.view.grid.key();
        let scanned = self.folder.scan()?;
        self.view.search.all_keys = scanned;
        self.view.search.unread_errors = if self.view.search.enabled {
            self.shared
                .ocr
                .retain_failed_keys(&self.view.search.all_keys)
        } else {
            0
        };
        self.view
            .search
            .texts
            .retain(|k, _| self.view.search.all_keys.contains(k));
        self.view
            .search
            .statuses
            .retain(|k, _| self.view.search.all_keys.contains(k));
        if self
            .view
            .search
            .current_doc
            .as_ref()
            .is_some_and(|(k, _)| !self.view.search.all_keys.contains(k))
        {
            self.view.search.current_doc = None;
        }
        let pinned = self
            .view
            .canvas
            .is_some()
            .then(|| self.view.grid.key())
            .flatten();
        let shown = self.view.search.filtered_keys_preserving(pinned);
        self.view.grid.update(shown);
        self.view.clear_focus();
        if self.view.grid.key() != prev_key {
            self.end_scroll_drag(true);
        } else if self
            .view
            .scroll_drag
            .is_some_and(|d| self.view.scrollbar(d.axis).is_none())
        {
            self.end_scroll_drag(false);
        }
        self.open_pending();
        let cleared_damaged: Vec<Key> = self
            .view
            .docs
            .iter()
            .filter(|(k, d)| d.damaged && !self.permanent_blocking_key(**k))
            .map(|(k, _)| *k)
            .collect();
        let mut cleared_any = false;
        for k in cleared_damaged {
            if !editor::load(&self.folder, k).damaged {
                self.clear_key_caches(k);
                cleared_any = true;
            }
        }
        if cleared_any {
            self.loader.invalidate();
            self.actions.index_loader = None;
            if self.view.search.enabled
                && let Ok(loader) = search::IndexLoader::spawn(
                    self.folder.path_root().to_path_buf(),
                    self.view.search.all_keys.clone(),
                    self.hwnd,
                )
            {
                self.actions.index_loader = Some(loader);
            }
            self.view.sync(&mut self.loader, &self.shared, &self.folder);
        }
        Ok(())
    }
    fn open_pending(&mut self) {
        let mut opened = false;
        {
            let v = &mut self.view;
            let mut pending = self.shared.show.lock().unwrap();
            if let Some(key) = *pending {
                // If an active search filter hides the newly arrived capture, clear the filter so
                // "open editor after capture" is never blocked.
                if !v.grid.items.iter().any(|item| item.key == key)
                    && v.search.all_keys.contains(&key)
                    && v.search.clear()
                {
                    let all = v.search.filtered_keys();
                    v.grid.update(all);
                }
                if let Some(i) = v.grid.items.iter().position(|item| item.key == key) {
                    pending.take();
                    if v.editor
                        .as_ref()
                        .is_some_and(|e| e.draft.is_some() || e.dragging())
                    {
                        v.notify("Capture ready. Finish the edit first");
                    } else {
                        v.grid.select(i);
                        v.canvas = Some(Canvas::default());
                        v.search.focused = false;
                        v.reset_scroll_interaction();
                        v.clear_focus();
                        opened = true;
                        if self.shared.session.lock().unwrap().contains_key(&key) {
                            v.notify("History off. Save as to keep this capture.")
                        }
                    }
                }
            }
        }
        if opened {
            self.release_capture_if_idle();
        }
    }
    pub(super) fn can_make_permanent(&self, key: Key) -> bool {
        if self.folder.has_session(key)
            || self.folder.has_permanent_pending(key.ticks)
            || self.view.saves.pending.contains_key(&key)
            || self.shared.flat.is_busy_for_key(key)
            || self.shared.permanent.is_active(key.ticks)
            || self
                .view
                .editor
                .as_ref()
                .is_some_and(|e| e.key == key && (e.draft.is_some() || e.dragging()))
        {
            return false;
        }
        if !self.folder.marks_path(key).is_file() {
            return false;
        }
        if let Some(loaded) = self.view.docs.get(&key) {
            return !loaded.damaged && !loaded.doc.0.is_empty();
        }
        let loaded = editor::load(&self.folder, key);
        !loaded.damaged && !loaded.doc.0.is_empty()
    }
    pub(super) fn apply_permanent_completed(
        &mut self,
        outcome: crate::history::permanent::PermanentOutcome,
    ) {
        let is_fully_completed = matches!(
            outcome,
            crate::history::permanent::PermanentOutcome::Completed { .. }
        );
        let (old_key, new_key) = match outcome {
            crate::history::permanent::PermanentOutcome::Completed {
                old_key, new_key, ..
            }
            | crate::history::permanent::PermanentOutcome::CompletedWithPendingCleanup {
                old_key,
                new_key,
                ..
            } => (old_key, new_key),
        };
        let was_selected = self.view.grid.key() == Some(old_key);
        let was_in_editor = self.view.canvas.is_some() && was_selected;

        for k in [old_key, new_key] {
            self.view.thumbs.remove(&k);
            if self.view.large.as_ref().is_some_and(|(lk, _)| *lk == k) {
                self.view.large = None;
            }
            self.view.docs.remove(&k);
            self.view.shared_keys.remove(&k);
            self.view.previous.remove(&k);
            self.view.saves.pending.remove(&k);
            self.view.search.texts.remove(&k);
            self.view.search.statuses.remove(&k);
            if self
                .view
                .search
                .current_doc
                .as_ref()
                .is_some_and(|(ck, _)| *ck == k)
            {
                self.view.search.current_doc = None;
            }
        }
        self.view.search.invalidate_rects();
        if self
            .view
            .editor
            .as_ref()
            .is_some_and(|e| e.key == old_key || e.key == new_key)
        {
            self.view.editor = None;
        }
        self.loader.invalidate();
        // Drop any in-flight search IndexLoader so pre-permanent OCR batches cannot re-insert old text.
        self.actions.index_loader = None;

        let _ = self.refresh();

        if self.view.search.enabled
            && let Ok(loader) = search::IndexLoader::spawn(
                self.folder.path_root().to_path_buf(),
                self.view.search.all_keys.clone(),
                self.hwnd,
            )
        {
            self.actions.index_loader = Some(loader);
        }

        if was_selected {
            if !self.view.grid.items.iter().any(|item| item.key == new_key)
                && self.view.search.all_keys.contains(&new_key)
                && self.view.search.clear()
            {
                let all = self.view.search.filtered_keys();
                self.view.grid.update(all);
            }
            if let Some(i) = self
                .view
                .grid
                .items
                .iter()
                .position(|item| item.key == new_key)
            {
                self.view.grid.select(i);
                if was_in_editor {
                    self.view.canvas = Some(Canvas::default());
                    if is_fully_completed {
                        self.view.docs.insert(new_key, editor::Loaded::default());
                        self.view.editor = Some(Editor::new(new_key, editor::Doc::default()));
                    }
                }
            }
        }
        self.view.clear_focus();
        self.view.sync(&mut self.loader, &self.shared, &self.folder);
    }
    fn clear_key_caches(&mut self, key: Key) {
        self.view.thumbs.remove(&key);
        if self.view.large.as_ref().is_some_and(|(lk, _)| *lk == key) {
            self.view.large = None;
        }
        self.view.docs.remove(&key);
        self.view.shared_keys.remove(&key);
        self.view.previous.remove(&key);
        self.view.saves.pending.remove(&key);
        self.view.search.texts.remove(&key);
        self.view.search.statuses.remove(&key);
        if self
            .view
            .search
            .current_doc
            .as_ref()
            .is_some_and(|(ck, _)| *ck == key)
        {
            self.view.search.current_doc = None;
        }
        self.view.search.invalidate_rects();
        if self.view.editor.as_ref().is_some_and(|e| e.key == key) {
            self.view.editor = None;
        }
    }
    pub(super) fn apply_permanent_failed(&mut self, key: Key) {
        self.clear_key_caches(key);
        self.loader.invalidate();
        self.actions.index_loader = None;
        if self.view.search.enabled
            && let Ok(loader) = search::IndexLoader::spawn(
                self.folder.path_root().to_path_buf(),
                self.view.search.all_keys.clone(),
                self.hwnd,
            )
        {
            self.actions.index_loader = Some(loader);
        }
        self.view.clear_focus();
        self.view.sync(&mut self.loader, &self.shared, &self.folder);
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
        if matches!(action, Copy | CopyPath | Save | MakePermanent)
            && let Some(e) = &v.editor
            && (e.draft.is_some() || e.dragging())
        {
            v.notify("Finish the edit first");
            return Ok(());
        }
        match action {
            Settings | Install => unreachable!(),
            Reset => {
                if !self.permanent_blocking_key(key)
                    && let Some(e) = &mut self.view.editor
                {
                    e.remove_all();
                }
            }
            Back => {
                self.view.canvas = None;
                self.view.clear_focus();
                self.end_scroll_drag(true);
                if self.view.search.has_query() {
                    self.apply_search_filter();
                }
            }
            Prev => self.move_by(-1),
            Next => self.move_by(1),
            Fit | Actual => {
                self.view.canvas = Some(Canvas {
                    actual: action == Actual,
                    ..Default::default()
                });
                self.end_scroll_drag(true);
            }
            Copy | CopyPath | Save | Delete | Share | DeleteShare | MakePermanent
                if self.actions.response.is_some() =>
            {
                v.notify("Action in progress")
            }
            Copy => self.actions.command = Some(Command::Copy(key, self.shared.capture_number())),
            CopyPath => self.actions.command = Some(Command::CopyPath(key)),
            Share => self.actions.command = Some(Command::Share(key)),
            DeleteShare => self.actions.command = Some(Command::DeleteShare(key)),
            MakePermanent => {
                if v.saves.pending.contains_key(&key) || self.shared.flat.is_busy_for_key(key) {
                    v.notify("Edits still saving · try again");
                } else if self.can_make_permanent(key) {
                    self.actions.command = Some(Command::MakePermanent(key));
                }
            }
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
        if vk == VK_F && ctrl && self.view.search.enabled {
            let typing_note = single && self.view.editor.as_ref().is_some_and(|e| e.typing);
            if !typing_note {
                if single {
                    self.view.canvas = None;
                    self.view.clear_focus();
                    self.end_scroll_drag(true);
                    if self.view.search.has_query() {
                        self.apply_search_filter();
                    }
                }
                self.view.search.focus_and_select_all();
                return Ok(true);
            }
        }
        if !single && self.view.search.enabled && self.view.search.focused {
            match vk {
                VK_ESCAPE => {
                    if self.view.search.clear() {
                        self.apply_search_filter();
                        return Ok(true);
                    }
                    self.view.search.focused = false;
                    unsafe {
                        PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?;
                    }
                    return Ok(true);
                }
                VK_BACK => {
                    if self.view.search.backspace() {
                        self.apply_search_filter();
                        return Ok(true);
                    }
                    return Ok(false);
                }
                VK_DELETE => {
                    if self.view.search.delete_forward() {
                        self.apply_search_filter();
                        return Ok(true);
                    }
                    return Ok(false);
                }
                VK_LEFT => return Ok(self.view.search.move_left()),
                VK_RIGHT => return Ok(self.view.search.move_right()),
                VK_HOME => return Ok(self.view.search.move_home()),
                VK_END => return Ok(self.view.search.move_end()),
                VK_A if ctrl => return Ok(self.view.search.select_all()),
                VK_V if ctrl => {
                    #[cfg(not(test))]
                    if let Some(pasted) = read_clipboard_text_for_search(self.hwnd)
                        && self.view.search.paste(&pasted)
                    {
                        self.apply_search_filter();
                        return Ok(true);
                    }
                    return Ok(false);
                }
                VK_RETURN => {
                    self.view.search.focused = false;
                    if self.view.grid.key().is_some() {
                        self.view.canvas = Some(Canvas::default());
                        self.view.clear_focus();
                        self.end_scroll_drag(true);
                    }
                    return Ok(true);
                }
                VK_DOWN => {
                    self.move_by(self.view.grid.cols as isize);
                    return Ok(true);
                }
                VK_UP => {
                    self.move_by(-(self.view.grid.cols as isize));
                    return Ok(true);
                }
                VK_TAB => {
                    self.view.search.focused = false;
                    self.cycle_focus(!shift);
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }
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
        let editor_blocked = self
            .view
            .editor
            .as_ref()
            .is_some_and(|e| self.permanent_blocking_key(e.key));
        if edit_key
            && !editor_blocked
            && let Some(e) = &mut self.view.editor
            && !self.view.docs.get(&e.key).is_some_and(|d| d.damaged)
        {
            let marks = e.changes.doc.0.len();
            if e.key(vk, ctrl) {
                if vk == VK_DELETE && e.changes.doc.0.len() < marks {
                    self.last_mark_delete = Some(Instant::now());
                }
                if !e.dragging() {
                    self.release_capture_if_idle();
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
            VK_ESCAPE if !single => {
                if self.view.search.enabled && self.view.search.clear() {
                    self.apply_search_filter();
                } else {
                    unsafe {
                        PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?;
                    }
                }
            }
            VK_ESCAPE => {
                self.view.canvas = None;
                self.view.clear_focus();
                self.end_scroll_drag(true);
                if self.view.search.has_query() {
                    self.apply_search_filter();
                }
            }
            VK_RETURN if !single && grid.key().is_some() => {
                self.view.canvas = Some(Canvas::default());
                self.view.clear_focus();
                self.end_scroll_drag(true);
            }
            VK_OEM_COMMA if ctrl => self.action(Action::Settings)?,
            VK_C if ctrl && shift => self.action(Action::CopyPath)?,
            VK_U if ctrl && shift && self.view.share_enabled() => self.action(Action::Share)?,
            VK_C if ctrl => self.action(Action::Copy)?,
            VK_S if ctrl => self.action(Action::Save)?,
            VK_DELETE => self.action(Action::Delete)?,
            VK_LEFT => self.move_by(-1),
            VK_RIGHT => self.move_by(1),
            VK_UP => self.move_by(-row),
            VK_DOWN => self.move_by(row),
            VK_HOME => {
                let selected = grid.selected as isize;
                self.move_by(-selected);
            }
            VK_END => {
                let len = grid.items.len() as isize;
                self.move_by(len);
            }
            VK_PRIOR => self.move_by(-page),
            VK_NEXT => self.move_by(page),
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
            WM_CHAR => {
                if self.view.canvas.is_none()
                    && self.view.search.enabled
                    && self.view.search.focused
                    && let Some(ch) = char::from_u32(msg.wParam.0 as u32)
                    && self.view.search.insert_char(ch)
                {
                    self.apply_search_filter();
                    return Ok(true);
                }
                Ok(false)
            }
            WM_KILLFOCUS => {
                let mut changed = self.view.clear_focus();
                if self.view.search.focused {
                    self.view.search.focused = false;
                    changed = true;
                }
                if self.view.cancel_drag() {
                    changed = true;
                }
                self.release_capture_if_idle();
                Ok(changed)
            }
            WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN | WM_NCXBUTTONDOWN
            | WM_XBUTTONDOWN | WM_ENTERMENULOOP | WM_INITMENUPOPUP | WM_SYSCOMMAND => {
                Ok(self.view.clear_focus())
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let cleared = self.view.clear_focus();
                if matches!(msg.message, WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
                    return Ok(cleared);
                }
                Ok(self.route_inner(msg, shift)? || cleared)
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
                if is_modifier_key(vk) {
                    return Ok(false);
                }
                let repeated = msg.lParam.0 & (1 << 30) != 0;
                let search_typing = self.view.canvas.is_none()
                    && self.view.search.enabled
                    && self.view.search.focused;
                if repeated
                    && ((matches!(vk, VK_RETURN | VK_SPACE) || (vk == VK_DELETE && !search_typing))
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
            _ => self.route_inner(msg, shift),
        }
    }
    fn route_inner(&mut self, msg: &MSG, shift: bool) -> Result<bool> {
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
        let bar_block_notice = self
            .view
            .editor
            .as_ref()
            .and_then(|e| self.permanent_block_notice(e.key));
        let v = &mut self.view;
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
                } else if let Some(notice) = bar_block_notice {
                    v.notify(notice);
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
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = (msg.wParam.0 >> 16) as i16 as i32;
                let step = v.grid.dp(88);
                if v.canvas.is_none() {
                    if msg.message == WM_MOUSEHWHEEL || v.scroll_drag.is_some() {
                        return Ok(false);
                    }
                    // Pass final scroll-offset direction (-delta = down) so remainders share one sign.
                    let px = scrollbar::wheel_step(&mut v.wheel_rem.1, -delta, step);
                    let before = v.grid.offset;
                    v.grid.offset = (v.grid.offset + px).clamp(0, v.grid.max);
                    if v.grid.offset == before && px != 0 {
                        v.wheel_rem.1 = 0;
                    }
                    v.grid.hover = None;
                    return Ok(v.grid.offset != before);
                }
                if v.scroll_drag.is_some()
                    || v.canvas
                        .as_ref()
                        .is_none_or(|c| !c.actual || c.drag.is_some())
                    || v.editor
                        .as_ref()
                        .is_some_and(|e| e.dragging() || e.popup || e.color_panel.is_some())
                {
                    return Ok(false);
                }
                let area = v.canvas_area();
                let Some((w, h)) = v.canvas_size() else {
                    return Ok(false);
                };
                let (mx, my) = Canvas::max_offset(area, w, h);
                let (dx, dy) = if msg.message == WM_MOUSEHWHEEL {
                    if mx == 0 {
                        return Ok(false);
                    }
                    // Windows WM_MOUSEHWHEEL is positive to the right, matching positive scroll offset.
                    let px = scrollbar::wheel_step(&mut v.wheel_rem.0, delta, step);
                    (px, 0)
                } else if shift || my == 0 {
                    if mx == 0 {
                        return Ok(false);
                    }
                    // Convert WM_MOUSEWHEEL to final offset direction (-delta = right) so Shift+wheel
                    // and WM_MOUSEHWHEEL accumulate with the same sign in wheel_rem.0.
                    let px = scrollbar::wheel_step(&mut v.wheel_rem.0, -delta, step);
                    (px, 0)
                } else {
                    let px = scrollbar::wheel_step(&mut v.wheel_rem.1, -delta, step);
                    (0, px)
                };
                if dx == 0 && dy == 0 {
                    return Ok(false);
                }
                let moved = v
                    .canvas
                    .as_mut()
                    .is_some_and(|c| c.scroll_by(area, w, h, dx, dy));
                if !moved {
                    if dx != 0 {
                        v.wheel_rem.0 = 0;
                    }
                    if dy != 0 {
                        v.wheel_rem.1 = 0;
                    }
                }
                return Ok(moved);
            }
            WM_LBUTTONUP => {
                if self.end_scroll_drag(false) {
                    self.view.scroll_hover = self.view.scrollbar_at(point).map(|b| b.axis);
                    return Ok(true);
                }
                let mut released = self.view.pressed.take().is_some();
                if let Some(e) = &mut self.view.editor {
                    released |= e.pressed.take().is_some();
                    if let Some(panel) = &mut e.color_panel {
                        released |= panel.pressed.take().is_some();
                    }
                }
                let area = self.view.canvas_area();
                if let (Some(c), Some(e)) = (&self.view.canvas, &mut self.view.editor)
                    && e.dragging()
                {
                    e.release(e.map(c, area), point);
                    self.release_capture_if_idle();
                    return Ok(true);
                }
                if let Some(canvas) = &mut self.view.canvas {
                    canvas.drag.take();
                }
                self.release_capture_if_idle();
                return Ok(released);
            }
            WM_MOUSEMOVE => {
                if let Some(drag) = self.view.scroll_drag {
                    let Some(bar) = self.view.scrollbar(drag.axis) else {
                        self.end_scroll_drag(false);
                        return Ok(true);
                    };
                    let next = bar.offset_for_drag(point, drag.grab);
                    return Ok(self.view.set_scroll_offset(drag.axis, next));
                }
                let v = &mut self.view;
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
                    let bar_overlay_open = v.canvas.is_some()
                        && v.editor
                            .as_ref()
                            .is_some_and(|e| e.popup || e.color_panel.is_some());
                    let scroll_hover = if bar_overlay_open {
                        None
                    } else {
                        v.scrollbar_at(point).map(|b| b.axis)
                    };
                    let clear_hover = v.canvas.is_none()
                        && v.grid.search_bar
                        && !v.search.query.is_empty()
                        && v.grid.search_clear_box().contains(point);
                    let hover = if v.canvas.is_none() && scroll_hover.is_none() && !clear_hover {
                        v.grid.hit(point)
                    } else {
                        None
                    };
                    let button = v.button_at(point);
                    if !tool_changed
                        && hover == v.grid.hover
                        && button == v.button
                        && scroll_hover == v.scroll_hover
                        && clear_hover == v.search.clear_hover
                    {
                        return Ok(false);
                    }
                    v.grid.hover = hover;
                    v.button = button;
                    v.scroll_hover = scroll_hover;
                    v.search.clear_hover = clear_hover;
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
                v.scroll_hover = None;
                v.search.clear_hover = false;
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
                let mut lost_search_focus = false;
                if msg.message == WM_LBUTTONDOWN && v.canvas.is_none() && v.grid.search_bar {
                    if !v.search.query.is_empty() && v.grid.search_clear_box().contains(point) {
                        v.search.clear();
                        v.search.focused = true;
                        self.apply_search_filter();
                        return Ok(true);
                    }
                    if v.grid.search_box().contains(point) {
                        v.search.focused = true;
                        v.search.selected_all = false;
                        v.search.cursor = v.search.query.len();
                        return Ok(true);
                    }
                    lost_search_focus = std::mem::replace(&mut v.search.focused, false);
                }
                if msg.message == WM_LBUTTONDOWN
                    && let Some(action) = v.button_at(point)
                {
                    v.pressed = Some(action);
                    self.action(action)?;
                    return Ok(true);
                }
                // Check scrollbars before the outside-canvas double-click return and before
                // cards, editor tools, double-click zoom, and picture drag so gutter clicks work
                // and pressing a bar never starts a tool, crop, selection, or color pick.
                if matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK)
                    && let Some(bar) = v.scrollbar_at(point)
                {
                    v.scroll_hover = Some(bar.axis);
                    v.grid.hover = None;
                    if bar.thumb_hit().contains(point) {
                        v.scroll_drag = Some(scrollbar::ScrollDrag {
                            axis: bar.axis,
                            grab: bar.coord(point) - bar.thumb_start(),
                        });
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    } else {
                        let next = bar.page_offset(point);
                        v.set_scroll_offset(bar.axis, next);
                        match bar.axis {
                            scrollbar::Axis::Vertical => v.wheel_rem.1 = 0,
                            scrollbar::Axis::Horizontal => v.wheel_rem.0 = 0,
                        }
                    }
                    return Ok(true);
                }
                if msg.message == WM_LBUTTONDBLCLK
                    && v.canvas.is_some()
                    && !v.canvas_area().contains(point)
                {
                    return Ok(false);
                }
                let area = v.canvas_area();
                let loaded = v.full().is_some();
                let size = v.canvas_size();
                if v.canvas.is_none() {
                    let Some(i) = v.grid.hit(point) else {
                        return Ok(lost_search_focus);
                    };
                    v.grid.selected = i;
                    if msg.message == WM_LBUTTONDBLCLK {
                        self.view.canvas = Some(Canvas::default());
                        self.view.clear_focus();
                        self.end_scroll_drag(true);
                    }
                } else if v.canvas_area().contains(point)
                    && let Some(canvas) = &mut v.canvas
                {
                    if loaded
                        && bar_block_notice.is_none()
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
                        self.end_scroll_drag(true);
                    } else if msg.message == WM_LBUTTONDOWN
                        && size.is_some_and(|(w, h)| canvas.can_pan(area, w, h))
                    {
                        canvas.drag = Some(point);
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
                }
                self.view.bind();
                *self.shared.pinned.lock().unwrap_or_else(|e| e.into_inner()) =
                    self.view.grid.key();
                if msg.message == WM_RBUTTONUP {
                    self.actions.command = self.view.grid.key().map(Command::Menu);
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
            let perm_notice = self
                .view
                .editor
                .as_ref()
                .and_then(|e| self.permanent_block_notice(e.key));
            if b != editor::bar::Button::Eyedropper
                && let Some(notice) = perm_notice
            {
                self.view.notify(notice);
            } else if b != editor::bar::Button::Eyedropper && damaged {
                self.view.notify("Unreadable edits · original only");
            } else if let Some(e) = &mut self.view.editor {
                e.button(b);
            }
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(not(test))]
fn read_clipboard_text_for_search(owner: HWND) -> Option<String> {
    use windows::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    };
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let max_u16 = (GlobalSize(hglobal) / 2).min(256);
            if max_u16 == 0 {
                return None;
            }
            let ptr = GlobalLock(hglobal).cast::<u16>();
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(s)
        })();
        let _ = CloseClipboard();
        result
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

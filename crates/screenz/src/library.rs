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
            let v_gutter = Area::new(
                area.right(),
                area.y,
                (self.grid.viewport.right() - area.right()).max(0),
                area.h,
            );
            let footer_y = self.grid.viewport.bottom() - self.grid.dp(52);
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
    fn refresh(&mut self) -> Result<()> {
        self.shared.changed.store(false, Ordering::Release);
        self.view.shared_keys.clear();
        let prev_key = self.view.grid.key();
        self.view.grid.update(self.folder.scan()?);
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
        Ok(())
    }
    fn open_pending(&mut self) {
        let mut opened = false;
        {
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
                    v.reset_scroll_interaction();
                    v.clear_focus();
                    opened = true;
                    if self.shared.session.lock().unwrap().contains_key(&key) {
                        v.notify("History off. Save as to keep this capture.")
                    }
                }
            }
        }
        if opened {
            self.release_capture_if_idle();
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
                self.view.canvas = None;
                self.view.clear_focus();
                self.end_scroll_drag(true);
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
            VK_ESCAPE if !single => unsafe {
                PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?
            },
            VK_ESCAPE => {
                self.view.canvas = None;
                self.view.clear_focus();
                self.end_scroll_drag(true);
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
            WM_KILLFOCUS => {
                let mut changed = self.view.clear_focus();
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
                    let hover = if v.canvas.is_none() && scroll_hover.is_none() {
                        v.grid.hit(point)
                    } else {
                        None
                    };
                    let button = v.button_at(point);
                    if !tool_changed
                        && hover == v.grid.hover
                        && button == v.button
                        && scroll_hover == v.scroll_hover
                    {
                        return Ok(false);
                    }
                    v.grid.hover = hover;
                    v.button = button;
                    v.scroll_hover = scroll_hover;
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
                        return Ok(false);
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

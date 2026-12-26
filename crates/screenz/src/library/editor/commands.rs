use super::*;
use crate::library::canvas::Canvas;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Map {
    pub image: Area,
    pub target: Area,
}
fn project(v: i32, a: i32, b: i32) -> i32 {
    (i64::from(v) * i64::from(b)).div_euclid(i64::from(a)) as i32
}
impl Map {
    pub fn at(self, (x, y): Point) -> Point {
        let (s, d) = (self.image, self.target);
        let pixel = |v: i32, span: i32, size: i32| {
            if v <= 0 {
                0
            } else if v >= span - 1 {
                size - 1
            } else {
                project(v, span, size)
            }
        };
        (
            s.x + pixel(x - d.x, d.w, s.w),
            s.y + pixel(y - d.y, d.h, s.h),
        )
    }
    // A single Fit pixel can stand for many source pixels. Round both edges
    // outwards so every source pixel covered by the drag is included.
    fn footprint(self, a: Point, b: Point) -> Option<Area> {
        let screen = Area::new(
            a.0.min(b.0),
            a.1.min(b.1),
            (a.0 - b.0).abs() + 1,
            (a.1 - b.1).abs() + 1,
        );
        let r = intersect(screen, self.target)?;
        let (s, d) = (self.image, self.target);
        let x = project(r.x - d.x, d.w, s.w);
        let y = project(r.y - d.y, d.h, s.h);
        let w = s.w - project(d.right() - r.right(), d.w, s.w) - x;
        let h = s.h - project(d.bottom() - r.bottom(), d.h, s.h) - y;
        Some(Area::new(s.x + x, s.y + y, w, h))
    }
    pub fn screen(self, (x, y): Point) -> Point {
        let (s, d) = (self.image, self.target);
        (
            d.x + project(x - s.x, s.w, d.w),
            d.y + project(y - s.y, s.h, d.h),
        )
    }
    pub fn rect(self, r: Area) -> Area {
        let (x, y) = self.screen((r.x, r.y));
        let (a, b) = self.screen((r.right(), r.bottom()));
        Area::new(x, y, (a - x).max(1), (b - y).max(1))
    }
}
#[derive(Clone)]
enum DragKind {
    Draw,
    Move,
    Corner(usize),
}
struct Drag {
    initial: Mark,
    from: Point,
    start: Point,
    kind: DragKind,
    moved: bool,
}
pub fn corners(m: &Mark) -> Vec<Point> {
    if m.tool == Tool::Arrow {
        return vec![m.a, m.b];
    }
    let r = m.rect();
    let (x, y) = (r.right() - 1, r.bottom() - 1);
    vec![(r.x, r.y), (x, r.y), (x, y), (r.x, y)]
}
fn hit(m: &Mark, p: Point, map: Map, tolerance: i32) -> bool {
    if m.tool != Tool::Arrow {
        return map.rect(m.rect()).contains(p);
    }
    let a = map.screen(m.a);
    let b = map.screen(m.b);
    let (dx, dy) = ((b.0 - a.0) as f64, (b.1 - a.1) as f64);
    let (x, y) = ((p.0 - a.0) as f64, (p.1 - a.1) as f64);
    let t = ((dx * x + dy * y) / (dx * dx + dy * dy).max(1.)).clamp(0., 1.);
    (x - dx * t).hypot(y - dy * t) <= f64::from(tolerance)
}
fn shift(m: &mut Mark, delta: Point, area: Area) {
    let r = m.rect();
    let dx = delta.0.clamp(area.x - r.x, area.right() - r.right());
    let dy = delta.1.clamp(area.y - r.y, area.bottom() - r.bottom());
    m.a = (m.a.0 + dx, m.a.1 + dy);
    m.b = (m.b.0 + dx, m.b.1 + dy);
}

pub struct Editor {
    pub backing: std::cell::RefCell<Option<super::overlay::Backing>>,
    pub key: Key,
    pub changes: Changes,
    pub tool: Tool,
    pub style: Style,
    pub selected: Option<usize>,
    pub draft: Option<Mark>,
    drag: Option<Drag>,
    pub typing: bool,
    pub warning: Option<&'static str>,
    pub popup: bool,
    pub hot: Option<super::bar::Button>,
    pub pressed: Option<super::bar::Button>,
    pub focus: Option<super::bar::Button>,
    pub color_panel: Option<crate::library::picker::ColorPanel>,
    pub last_picked: Option<[u8; 3]>,
    pub pick_requested: bool,
}
impl Editor {
    pub fn new(key: Key, doc: Doc) -> Self {
        Self {
            backing: Default::default(),
            key,
            changes: Changes {
                doc,
                ..Default::default()
            },
            tool: Tool::Select,
            style: Style::default_for(key),
            selected: None,
            draft: None,
            drag: None,
            typing: false,
            warning: None,
            popup: false,
            hot: None,
            pressed: None,
            focus: None,
            color_panel: None,
            last_picked: None,
            pick_requested: false,
        }
    }
    pub fn active(&self) -> Option<&Mark> {
        self.draft
            .as_ref()
            .or_else(|| self.selected.and_then(|i| self.changes.doc.0.get(i)))
    }
    pub fn region(&self) -> Area {
        if self.tool == Tool::Crop {
            bounds(self.key)
        } else {
            self.changes.doc.region(bounds(self.key))
        }
    }
    pub fn map(&self, c: &Canvas, area: Area) -> Map {
        let image = self.region();
        Map {
            image,
            target: c.target(area, image.w as u32, image.h as u32),
        }
    }
    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.draft = None;
        self.drag = None;
        self.popup = false;
        self.typing = false;
    }
    pub fn choose(&mut self, tool: Tool) {
        self.clear_selection();
        self.tool = tool;
        if tool == Tool::Crop {
            self.selected = self.changes.doc.crop();
        }
    }
    pub fn undo(&mut self, redo: bool) {
        self.clear_selection();
        self.changes.step(redo);
        if self.tool == Tool::Crop {
            self.selected = self.changes.doc.crop()
        }
    }
    pub fn remove_all(&mut self) {
        self.choose(Tool::Select);
        self.changes.apply(Doc::default());
    }
    pub fn set_style(&mut self, style: Style) {
        self.popup = false;
        self.style = style;
        if let Some(m) = &mut self.draft {
            m.style = style
        } else if let Some(i) = self.selected {
            let mut doc = self.changes.doc.clone();
            let mark = &mut doc.0[i];
            let old = mark.style;
            mark.style = style;
            if mark.tool == Tool::Text
                && old.width != style.width
                && render::fit_text(mark, self.region(), false).is_err()
            {
                self.warning = Some("Larger text does not fit the crop");
                self.style = old;
                return;
            }
            self.changes.apply(doc);
        }
    }
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
    pub fn cancel_drag(&mut self) {
        if self.drag.take().is_some() {
            self.draft = None;
        }
    }
    fn commit(&mut self) {
        let Some(m) = self.draft.take() else { return };
        let mut doc = self.changes.doc.clone();
        if let Some(i) = self.selected {
            doc.0[i] = m
        } else {
            doc.0.push(m);
            self.selected = Some(doc.0.len() - 1)
        }
        if doc.valid(bounds(self.key)) {
            self.changes.apply(doc)
        } else {
            self.clear_selection()
        }
    }
    pub fn finish_text(&mut self, s: &str) -> Result<()> {
        let Some(m) = &mut self.draft else {
            return Ok(());
        };
        if !self.typing {
            return Ok(());
        }
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let other_text: usize = self
            .changes
            .doc
            .0
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != self.selected)
            .map(|(_, m)| m.text.len())
            .sum();
        if !text_fits(&s) || other_text + s.len() > 65536 || s.contains('\0') {
            return Err("invalid text length".into());
        }
        if s.trim().is_empty() {
            self.typing = false;
            self.draft = None;
            return Ok(());
        }
        let mut next = m.clone();
        next.text = s.into();
        render::fit_text(&mut next, self.region(), false)?;
        self.draft = Some(next);
        self.typing = false;
        self.commit();
        Ok(())
    }
    pub fn apply_crop(&mut self) {
        if self.tool == Tool::Crop {
            self.drag = None;
            if let Some(crop) = self.draft.as_ref().map(Mark::rect)
                && self.changes.doc.0.iter().any(|m| {
                    m.tool == Tool::Text
                        && intersect(m.rect(), crop).is_some_and(|part| part != m.rect())
                })
            {
                self.warning = Some("Crop cuts a label. Ctrl+Z to undo.");
            }
            self.commit();
            self.choose(Tool::Select)
        }
    }
    pub fn hits_interactive(&self, map: Map, p: Point, tolerance: i32) -> bool {
        let near = |m: &Mark| {
            corners(m).iter().any(|&a| {
                let (x, y) = map.screen(a);
                (p.0 - x).abs() <= tolerance && (p.1 - y).abs() <= tolerance
            })
        };
        if self
            .active()
            .is_some_and(|m| near(m) || hit(m, p, map, tolerance))
        {
            return true;
        }
        self.tool == Tool::Select
            && self
                .changes
                .doc
                .0
                .iter()
                .any(|m| m.tool != Tool::Crop && hit(m, p, map, tolerance))
    }
    pub fn press(&mut self, map: Map, p: Point, tolerance: i32, double: bool) -> bool {
        if double && self.tool == Tool::Crop {
            self.apply_crop();
            return true;
        }
        let near = |m: &Mark| {
            corners(m).iter().position(|&a| {
                let (x, y) = map.screen(a);
                (p.0 - x).abs() <= tolerance && (p.1 - y).abs() <= tolerance
            })
        };
        let mut existing = self
            .active()
            .filter(|m| {
                matches!(self.tool, Tool::Select | Tool::Crop)
                    && (near(m).is_some() || hit(m, p, map, tolerance))
            })
            .cloned();
        if existing.is_none() && self.tool == Tool::Select {
            self.selected = self
                .changes
                .doc
                .0
                .iter()
                .rposition(|m| m.tool != Tool::Crop && hit(m, p, map, tolerance));
            existing = self.active().cloned();
        }
        if existing.is_none() && self.tool == Tool::Select {
            return false;
        }
        let p = if matches!(self.tool, Tool::Select | Tool::Crop) {
            p
        } else {
            let r = map.target;
            (
                p.0.clamp(r.x, r.right() - 1),
                p.1.clamp(r.y, r.bottom() - 1),
            )
        };
        let from = map.at(p);
        let (initial, kind) = if let Some(m) = existing {
            self.style = m.style;
            if double && m.tool == Tool::Text {
                self.draft = Some(m);
                self.typing = true;
                return true;
            }
            let kind = near(&m).map_or(DragKind::Move, DragKind::Corner);
            (m, kind)
        } else {
            if self.changes.doc.0.len() >= 256
                && (self.tool != Tool::Crop || self.changes.doc.crop().is_none())
            {
                return true;
            }
            self.selected = if self.tool == Tool::Crop {
                self.changes.doc.crop()
            } else {
                None
            };
            (Mark::new(self.tool, from, from, self.style), DragKind::Draw)
        };
        self.hot = None;
        self.draft = Some(initial.clone());
        self.drag = Some(Drag {
            initial,
            from,
            start: p,
            moved: false,
            kind,
        });
        true
    }
    pub fn motion(&mut self, map: Map, p: Point) {
        let Some(d) = &mut self.drag else { return };
        d.moved |= p != d.start;
        let to = map.at(p);
        let mut m = d.initial.clone();
        match d.kind {
            DragKind::Draw if matches!(m.tool, Tool::Blur | Tool::Crop) => {
                let Some(rect) = map.footprint(d.start, p) else {
                    self.draft = None;
                    return;
                };
                m.set_rect(rect);
            }
            DragKind::Draw => m.b = to,
            DragKind::Move => shift(&mut m, (to.0 - d.from.0, to.1 - d.from.1), bounds(self.key)),
            DragKind::Corner(n) if m.tool == Tool::Arrow => {
                if n == 0 {
                    m.a = to
                } else {
                    m.b = to
                }
            }
            DragKind::Corner(n) => {
                m.a = corners(&m)[(n + 2) % 4];
                m.b = to;
                if matches!(m.tool, Tool::Blur | Tool::Crop) {
                    let t = map.target;
                    let hit = (
                        p.0.clamp(t.x, t.right() - 1),
                        p.1.clamp(t.y, t.bottom() - 1),
                    );
                    if let Some(cell) = map.footprint(hit, hit) {
                        m.b = (
                            if m.a.0 < to.0 {
                                cell.right() - 1
                            } else {
                                cell.x
                            },
                            if m.a.1 < to.1 {
                                cell.bottom() - 1
                            } else {
                                cell.y
                            },
                        );
                    }
                }
            }
        }
        self.draft = Some(m);
    }
    pub fn release(&mut self, map: Map, p: Point) {
        let Some(d) = &self.drag else { return };
        let drawing = matches!(d.kind, DragKind::Draw);
        if drawing && p == d.start && matches!(d.initial.tool, Tool::Blur | Tool::Crop) {
            self.cancel_drag();
            return;
        }
        // Fit can map a corner and a release outside the image to the same source pixel.
        let corner = matches!(d.kind, DragKind::Corner(_));
        let unchanged = if corner {
            p == d.start && !d.moved
        } else {
            map.at(p) == d.from
        };
        if !drawing && unchanged {
            self.draft = if self.tool == Tool::Crop {
                Some(d.initial.clone())
            } else {
                None
            };
            self.drag = None;
            return;
        }
        if !corner || p != d.start {
            self.motion(map, p);
        }
        self.drag = None;
        let area = self.region();
        if let Some(m) = &mut self.draft {
            if drawing && m.tool == Tool::Text {
                // The native control has its own minimum size. Keep the image anchor
                // until the actual label can be measured.
                self.typing = true;
                return;
            }
            if m.tool == Tool::Text && render::fit_text(m, area, true).is_err() {
                self.warning = Some("Text does not fit the crop");
                self.draft = None;
                return;
            }
            if drawing && m.a == m.b {
                self.draft = None;
                return;
            }
        }
        if self.tool != Tool::Crop {
            self.commit()
        }
    }
    pub fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool) -> bool {
        if self.typing || vk != VK_ESCAPE && self.dragging() {
            return true;
        }
        if vk == VK_ESCAPE {
            if self.color_panel.is_some() {
                self.color_panel = None
            } else if self.popup {
                self.popup = false
            } else if self.tool == Tool::Crop {
                self.choose(Tool::Select)
            } else if self.selected.is_some() || self.drag.is_some() || self.draft.is_some() {
                self.clear_selection()
            } else if self.tool != Tool::Select {
                self.choose(Tool::Select)
            } else {
                return false;
            }
            return true;
        }
        if ctrl {
            if vk == VK_DELETE && self.selected.is_some() {
                return true;
            }
            if matches!(vk, VK_Y | VK_Z) {
                self.undo(vk == VK_Y);
                return true;
            }
            return false;
        }
        if vk == VK_I {
            self.popup = false;
            self.color_panel = None;
            self.pick_requested = true;
            return true;
        }
        if let Some(i) = [VK_V, VK_C, VK_A, VK_B, VK_T, VK_X]
            .iter()
            .position(|k| *k == vk)
        {
            self.choose(TOOLS[i]);
            return true;
        }
        if vk == VK_RETURN && self.tool == Tool::Crop {
            self.apply_crop();
            return true;
        }
        if vk == VK_DELETE {
            if let Some(i) = self.selected {
                let mut d = self.changes.doc.clone();
                d.0.remove(i);
                self.changes.apply(d);
                self.clear_selection();
                return true;
            }
            if self.tool != Tool::Select {
                self.clear_selection();
                return true;
            }
        }
        if self.active().is_none() {
            return false;
        }
        let delta = match vk {
            VK_LEFT => (-1, 0),
            VK_RIGHT => (1, 0),
            VK_UP => (0, -1),
            VK_DOWN => (0, 1),
            _ => return false,
        };
        let mut mark = self.active().unwrap().clone();
        shift(&mut mark, delta, bounds(self.key));
        if mark.tool == Tool::Text && render::fit_text(&mut mark, self.region(), true).is_err() {
            self.warning = Some("Text does not fit the crop");
            return true;
        }
        self.draft = Some(mark);
        if self.tool != Tool::Crop {
            self.commit()
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (Editor, Map) {
        let key = Key {
            width: 1000,
            height: 600,
            ticks: 12,
        };
        let e = Editor::new(key, Doc::default());
        let m = e.map(&Canvas::default(), Area::new(0, 0, 1000, 600));
        (e, m)
    }
    fn draw(e: &mut Editor, map: Map, a: Point, b: Point) {
        assert!(e.press(map, a, 6, false));
        e.motion(map, b);
        e.release(map, b);
    }
    #[test]
    fn selection_and_shortcuts_never_change_the_original_on_their_own() {
        let (mut e, m) = setup();
        assert!(!e.press(m, (10, 10), 6, false));
        for (key, tool) in [VK_V, VK_C, VK_A, VK_B, VK_T, VK_X].into_iter().zip(TOOLS) {
            assert!(e.key(key, false));
            assert_eq!(e.tool, tool);
            assert!(e.changes.undo.is_empty());
            assert!(e.changes.doc.0.is_empty());
        }
        assert!(!e.key(VK_C, true));
        assert_eq!(e.tool, Tool::Blur);
        draw(&mut e, m, (20, 30), (220, 130));
        assert_eq!(e.selected, Some(0));
        assert_eq!(e.tool, Tool::Blur);
        assert!(e.key(VK_ESCAPE, false));
        assert!(e.selected.is_none());
        assert!(e.key(VK_ESCAPE, false));
        assert_eq!(e.tool, Tool::Select);
        assert!(!e.key(VK_ESCAPE, false));
        assert!(!e.press(m, (700, 22), 6, false));
        assert!(e.changes.doc.0.len() == 1);
    }
    #[test]
    fn drawing_tools_always_start_a_new_mark() {
        for tool in [Tool::Arrow, Tool::Box, Tool::Text, Tool::Blur] {
            let (mut e, m) = setup();
            e.choose(tool);
            for end in [(90, 110), (220, 175)] {
                draw(&mut e, m, (50, 60), end);
                if tool == Tool::Text {
                    e.finish_text("test").unwrap();
                }
            }
            assert_eq!(e.changes.doc.0.len(), 2);
            assert_eq!(e.tool, tool);
            assert_eq!(e.changes.doc.0[0].a, (50, 60));
            assert_eq!(e.changes.doc.0[1].a, (50, 60));
            e.undo(false);
            assert_eq!(e.changes.doc.0.len(), 1);
            assert!(e.press(m, (-20, 50), 6, false));
            e.motion(m, (150, 70));
            assert_eq!(e.active().unwrap().a, (0, 50));
        }
    }
    #[test]
    fn drag_handles_keyboard_and_undo_stay_in_image_pixels() {
        let (mut e, m) = setup();
        e.choose(Tool::Box);
        draw(&mut e, m, (10, 20), (110, 120));
        e.choose(Tool::Select);
        draw(&mut e, m, (35, 60), (60, 90));
        assert_eq!(e.active().unwrap().a, (35, 50));
        draw(&mut e, m, (135, 150), (300, 240));
        assert_eq!(e.active().unwrap().rect(), Area::new(35, 50, 266, 191));
        e.key(VK_RIGHT, false);
        assert_eq!(e.active().unwrap().rect().x, 36);
        e.key(VK_DELETE, false);
        assert_eq!(e.changes.doc, Doc::default());
        e.key(VK_Z, true);
        assert_eq!(e.changes.doc.0.len(), 1);
        e.key(VK_Y, true);
        assert_eq!(e.changes.doc, Doc::default());
        e.choose(Tool::Arrow);
        draw(&mut e, m, (500, 300), (300, 150));
        e.choose(Tool::Select);
        assert!(!e.press(m, (495, 155), 5, false));
        draw(&mut e, m, (400, 225), (402, 227));
        assert_eq!(e.active().unwrap().a, (502, 302));
        draw(&mut e, m, (302, 152), (-999, -999));
        assert_eq!(e.active().unwrap().b, (0, 0));
        let doc = e.changes.doc.clone();
        e.remove_all();
        assert!(e.changes.doc.0.is_empty());
        e.undo(false);
        assert_eq!(doc, e.changes.doc);
    }
    #[test]
    fn crop_preview_apply_remove_and_restore_after_pan() {
        let (mut e, m) = setup();
        e.choose(Tool::Crop);
        draw(&mut e, m, (20, 40), (719, 339));
        assert_eq!(e.changes.doc, Doc::default());
        e.key(VK_RETURN, false);
        assert_eq!(e.region(), Area::new(20, 40, 700, 300));
        let area = Area::new(10, 10, 350, 150);
        let map = e.map(&Canvas::default(), area);
        assert_eq!(map.at((60, 60)), (120, 140));
        let c = Canvas {
            actual: true,
            pan: (90, -27),
            drag: None,
        };
        let pan = e.map(&c, area);
        assert_eq!(pan.at(pan.screen((244, 200))), (244, 200));
        e.choose(Tool::Crop);
        draw(&mut e, m, (20, 40), (50, 70));
        e.key(VK_ESCAPE, false);
        assert_eq!(e.region(), Area::new(20, 40, 700, 300));
        e.choose(Tool::Crop);
        draw(&mut e, m, (719, 339), (799, 380));
        assert!(e.press(m, (500, 160), 4, true));
        assert_eq!(e.region().w, 780);
        e.choose(Tool::Crop);
        e.key(VK_DELETE, false);
        assert!(e.changes.doc.0.is_empty());
        e.choose(Tool::Select);
        e.undo(false);
        assert_eq!(e.region().w, 780)
    }
    #[test]
    fn text_composition_commits_unicode_and_line_breaks_once() {
        let (mut e, m) = setup();
        e.choose(Tool::Text);
        draw(&mut e, m, (910, 580), (910, 580));
        assert!(e.typing);
        assert!(e.changes.doc.0.is_empty());
        e.finish_text("Écran\r\n日本語 🦀").unwrap();
        assert_eq!(e.active().unwrap().text.as_ref(), "Écran\n日本語 🦀");
        assert_eq!(e.changes.undo.len(), 1);
        let r = e.active().unwrap().rect();
        assert_eq!(r.bottom(), 600);
        e.choose(Tool::Select);
        assert!(e.press(m, (r.x + 15, r.y + 15), 4, true));
        assert!(e.typing);
        e.finish_text("New").unwrap();
        assert_eq!(e.changes.doc.0.len(), 1);
        e.undo(false);
        assert!(e.changes.doc.0[0].text.contains("日本語"));
    }
}

#[cfg(test)]
mod editor_edge_cases {
    use super::*;
    use crate::history::{
        codec::{Codec, Format},
        files::Temp,
    };
    use crate::library::paint::Surface;
    use windows::Win32::Graphics::Gdi::DT_LEFT;
    fn editor(width: u32, height: u32) -> Editor {
        Editor::new(
            Key {
                width,
                height,
                ticks: 1,
            },
            Doc::default(),
        )
    }
    #[test]
    fn blank_label_lines() {
        let img = Bgra8Image::new_zeroed(640, 480).unwrap();
        let mut heights = Vec::new();
        for value in ["\n\n", "     ", "A", "\nA", "A\n", "A\n\nA"] {
            let mut e = editor(640, 480);
            e.choose(Tool::Text);
            let map = Map {
                image: bounds(e.key),
                target: bounds(e.key),
            };
            assert!(e.press(map, (20, 20), 4, false));
            e.release(map, (20, 20));
            e.finish_text(value).unwrap();
            assert!(!e.typing);
            if value.trim().is_empty() {
                assert!(e.changes.doc.0.is_empty());
                continue;
            }
            let label = e.active().unwrap();
            assert_eq!(label.text.as_ref(), value);
            heights.push(label.rect().h);
            render::Render::new(&img, &e.changes.doc).unwrap();
        }
        let line = heights[1] - heights[0];
        assert!(line > 0);
        assert_eq!(heights[2], heights[1]);
        assert_eq!(heights[3], heights[0] + 2 * line);
    }

    #[test]
    fn corner_round_trip() {
        for kind in [Tool::Blur, Tool::Crop] {
            for i in 0..4 {
                let mut e = editor(1400, 8000);
                let map = e.map(&Canvas::default(), Area::new(31, 24, 955, 554));
                let mark = Mark::new(kind, (6, 11), (1393, 7988), e.style);
                e.changes.apply(Doc(vec![mark.clone()]));
                e.choose(if kind == Tool::Blur {
                    Tool::Select
                } else {
                    kind
                });
                e.selected = Some(0);
                let p = map.screen(corners(e.active().unwrap())[i]);
                assert!(e.press(map, p, 4, false));
                e.release(map, p);
                assert_eq!(e.changes.doc.0[0], mark);
                assert!(e.press(map, p, 4, false));
                e.motion(map, (p.0 - 8, p.1 - 8));
                if i % 2 == 0 {
                    e.motion(map, p);
                }
                let shown = e.active().unwrap().clone();
                e.release(map, p);
                if kind == Tool::Crop {
                    e.apply_crop();
                }
                assert_eq!(e.changes.doc.0[0], shown);
            }
        }
    }
    #[test]
    fn corner_release_matches_export() {
        let tmp = Temp::new();
        let codec = Codec::new().unwrap();
        let mut e = editor(1400, 8000);
        let full = bounds(e.key);
        let map = e.map(&Canvas::default(), Area::new(31, 24, 955, 554));
        let t = map.target;
        for kind in [Tool::Blur, Tool::Crop] {
            let mark = Mark::new(kind, (6, 11), (1393, 7988), e.style);
            for (i, to) in [
                (2, (t.right() + 4, t.bottom() + 4)),
                (0, (t.x - 4, t.y - 4)),
                (1, (t.right() + 4, t.y - 4)),
                (3, (t.x - 4, t.bottom() + 4)),
            ] {
                e.changes.apply(Doc(vec![mark.clone()]));
                e.choose(if kind == Tool::Blur {
                    Tool::Select
                } else {
                    kind
                });
                e.selected = Some(0);
                let start = map.screen(corners(e.active().unwrap())[i]);
                assert_eq!(map.at(start), map.at(to));
                assert!(e.press(map, start, 4, false));
                e.motion(map, to);
                let shown = e.active().unwrap().clone();
                assert!(shown.rect().contains(map.at(to)));
                e.release(map, to);
                if kind == Tool::Crop {
                    e.apply_crop();
                }
                assert_eq!(e.changes.doc.0[0], shown);
            }
            e.choose(if kind == Tool::Blur {
                Tool::Select
            } else {
                kind
            });
            e.selected = Some(0);
            for (i, to) in [
                (0, (t.x - 5, t.y - 5)),
                (2, (t.right() + 5, t.bottom() + 5)),
            ] {
                let start = map.screen(corners(e.active().unwrap())[i]);
                assert!(e.press(map, start, 4, false));
                e.release(map, to);
            }
            if kind == Tool::Crop {
                e.apply_crop();
            }
            assert_eq!(e.changes.doc.0[0].rect(), full);
            let img = Bgra8Image::new_zeroed(1400, 8000).unwrap();
            let path = tmp.0.join("corners.png");
            let r = render::Render::new(&img, &e.changes.doc).unwrap();
            codec
                .write_edit(&std::fs::File::create(&path).unwrap(), Format::Png, &r)
                .unwrap();
            drop(img);
            let out = codec.decode(&std::fs::read(path).unwrap(), false).unwrap();
            assert_eq!((out.width(), out.height()), (1400, 8000));
            if kind == Tool::Blur {
                assert!(out.pixels().as_chunks::<4>().0.iter().all(|p| p[1] > 0));
            }
        }
    }
    #[test]
    fn fit_edges_export() {
        let temp = Temp::new();
        let codec = Codec::new().unwrap();
        for (w, h) in [(1400, 8000), (1400, 20000), (1920, 1080), (220, 800)] {
            let mut e = editor(w, h);
            for dpi in [96, 120, 144] {
                let d = |x| crate::geometry::scaled(x, dpi);
                let map = e.map(&Canvas::default(), Area::new(31, 24, d(955), d(554)));
                let t = map.target;
                let start = (t.x, t.y);
                let end = (t.right() - 1, t.bottom() - 1);
                let past = (t.right() + 16, t.bottom() + 20);
                let before = (t.x - 25, t.y - 19);
                assert_eq!(map.at(start), (0, 0));
                assert_eq!(map.at(end), (w as i32 - 1, h as i32 - 1));
                for (from, to) in [(start, past), (end, before), (before, past), (past, before)] {
                    for tool in [Tool::Crop, Tool::Blur] {
                        e.remove_all();
                        e.choose(tool);
                        assert!(e.press(map, from, 5, false));
                        e.release(map, to);
                        if tool == Tool::Crop {
                            e.apply_crop();
                        }
                        assert_eq!(e.changes.doc.0[0].rect(), bounds(e.key));
                    }
                }
                if (w, h, dpi) == (1400, 8000, 96) || w == 220 {
                    let src = Bgra8Image::new_zeroed(w, h).unwrap();
                    let dest = temp.0.join("private.png");
                    let r = render::Render::new(&src, &e.changes.doc).unwrap();
                    codec
                        .write_edit(&std::fs::File::create(&dest).unwrap(), Format::Png, &r)
                        .unwrap();
                    let out = codec.decode(&std::fs::read(dest).unwrap(), false).unwrap();
                    assert!(
                        out.pixels()
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .all(|p| p[0] > 0 && p[1] > 0 && p[2] > 0)
                    );
                }
            }
        }
    }
    #[test]
    fn wide_text_and_resize() {
        let mut e = editor(1400, 800);
        let crop = Area::new(80, 60, 1190, 640);
        let mut m = Mark::new(Tool::Crop, (0, 0), (1, 1), e.style);
        m.set_rect(crop);
        e.changes.apply(Doc(vec![m]));
        e.choose(Tool::Text);
        let map = Map {
            image: crop,
            target: crop,
        };
        let p = (crop.right() - 4, crop.bottom() - 4);
        e.press(map, p, 4, false);
        e.release(map, p);
        let line = "WWWWWWWWWWWWWWWWWWWW";
        e.finish_text(&format!(
            "{line}\n漢字測試文字測試文字測試文字測試文字測試文字"
        ))
        .unwrap();
        for width in [1, 2, 0] {
            e.set_style(Style { color: 3, width });
            let label = e.active().unwrap();
            let r = label.rect();
            let mut reference = Surface::label(1300, 100).unwrap();
            reference.fill(Area::new(0, 0, 1300, 100), 0, 0);
            reference.text(
                Area::new(0, 0, 1300, 100),
                line,
                label.style.font(),
                0xffffff,
                600,
                DT_LEFT,
            );
            let right = reference
                .pixels()
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, p)| p[1] > 20)
                .map(|(i, _)| i % 1300)
                .max()
                .unwrap();
            assert!(
                r.w > right as i32,
                "width {} for ink ending at {}",
                r.w,
                right
            );
            assert_eq!(intersect(r, crop), Some(r));
            assert!(r.h >= label.style.font() * 2);
        }
    }
    #[test]
    fn too_large_for_crop_keeps_text_editable() {
        let mut e = editor(900, 700);
        e.changes.apply(Doc(vec![Mark::new(
            Tool::Crop,
            (60, 90),
            (150, 170),
            e.style,
        )]));
        e.choose(Tool::Text);
        let map = Map {
            image: e.region(),
            target: e.region(),
        };
        e.press(map, (142, 163), 5, false);
        e.release(map, (142, 163));
        assert!(e.finish_text("WWWWWWWWWW").is_err());
        assert!(e.typing && e.draft.is_some());
        assert_eq!(e.changes.doc.0.len(), 1);
        e.finish_text("WWW").unwrap();
        assert_eq!(
            intersect(e.active().unwrap().rect(), e.region()),
            Some(e.active().unwrap().rect())
        );
        let before = e.changes.doc.clone();
        e.set_style(Style { color: 0, width: 2 });
        assert_eq!(e.changes.doc, before);
        assert!(e.warning.is_some());
    }
}

#[test]
fn export_excludes_private_edges() {
    use crate::history::{
        codec::{Codec, Format},
        files::Temp,
    };
    let t = Temp::new();
    let codec = Codec::new().unwrap();
    let mut e = Editor::new(
        Key {
            width: 1400,
            height: 8000,
            ticks: 2,
        },
        Doc::default(),
    );
    let map = e.map(&Canvas::default(), Area::new(31, 24, 955, 554));
    let r = map.target;
    e.choose(Tool::Blur);
    assert!(e.press(map, (r.x, r.y), 5, false));
    e.release(map, (r.right() + 4, r.bottom() + 8));
    let img = Bgra8Image::new_zeroed(1400, 8000).unwrap();
    let name = t.0.join("private.png");
    codec
        .write_edit(
            &std::fs::File::create(&name).unwrap(),
            Format::Png,
            &render::Render::new(&img, &e.changes.doc).unwrap(),
        )
        .unwrap();
    drop(img);
    let out = codec.decode(&std::fs::read(&name).unwrap(), false).unwrap();
    assert!(out.row(7999).as_chunks::<4>().0.iter().all(|p| p[1] > 0));
    assert!((0..8000).all(|y| out.row(y)[1399 * 4] > 0));
}

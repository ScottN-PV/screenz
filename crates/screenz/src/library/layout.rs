use crate::{
    geometry::scaled,
    history::files::{Key, local_time, utc_now},
};
use windows::Win32::{Foundation::SYSTEMTIME, System::Time::SystemTimeToFileTime};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl Area {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(self) -> i32 {
        self.y + self.h
    }
    pub fn contains(self, (x, y): (i32, i32)) -> bool {
        (self.x..self.right()).contains(&x) && (self.y..self.bottom()).contains(&y)
    }
    pub fn offset(self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }
    pub fn inset(self, n: i32) -> Self {
        Self::new(self.x + n, self.y + n, self.w - 2 * n, self.h - 2 * n)
    }
    pub fn fit(self, w: u32, h: u32) -> Self {
        let scale = (self.w as f64 / w as f64).min(self.h as f64 / h as f64);
        let w = (w as f64 * scale).round().max(1.) as i32;
        let h = (h as f64 * scale).round().max(1.) as i32;
        Self::new(self.x + (self.w - w) / 2, self.y + (self.h - h) / 2, w, h)
    }
}
pub struct Item {
    pub key: Key,
    pub time: String,
    pub size: String,
    pub date: String,
    pub stamp: String,
}
fn day(t: SYSTEMTIME) -> i64 {
    let date = SYSTEMTIME {
        wYear: t.wYear,
        wMonth: t.wMonth,
        wDay: t.wDay,
        ..Default::default()
    };
    let mut file = Default::default();
    if unsafe { SystemTimeToFileTime(&date, &mut file) }.is_err() {
        return 0;
    }
    ((i64::from(file.dwHighDateTime) << 32) + i64::from(file.dwLowDateTime)) / 864000000000
}
impl Item {
    fn new(key: Key, today: i64) -> Self {
        let t = local_time(key.ticks).unwrap_or_default();
        let date = match today - day(t) {
            0 => "Today".to_owned(),
            1 => "Yesterday".to_owned(),
            _ => format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
        };
        let time = format!(
            "{}:{:02} {}",
            (t.wHour + 11) % 12 + 1,
            t.wMinute,
            if t.wHour < 12 { "AM" } else { "PM" }
        );
        let stamp = format!(
            "Screenz {:04}-{:02}-{:02} {:02}{:02}{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        Self {
            key,
            date,
            time,
            stamp,
            size: format!("{} × {}", key.width, key.height),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Install,
    Settings,
    Copy,
    CopyPath,
    Save,
    Delete,
    Reset,
    Back,
    Fit,
    Actual,
    Prev,
    Next,
    Share,
    DeleteShare,
    MakePermanent,
}
impl Action {
    pub fn button_label(self) -> &'static str {
        match self {
            Self::Copy => "Copy image",
            Self::CopyPath => "Copy path",
            Self::Save => "Save as",
            Self::Delete => "Delete",
            Self::Fit => "Fit",
            Self::Actual => "100%",
            Self::Share => "Share",
            Self::DeleteShare => "Delete link",
            Self::Install
            | Self::Settings
            | Self::Reset
            | Self::Back
            | Self::Prev
            | Self::Next
            | Self::MakePermanent => "",
        }
    }

    pub fn accessible_name(self) -> &'static str {
        match self {
            Self::Copy => "Copy image",
            Self::CopyPath => "Copy path",
            Self::Save => "Save as",
            Self::Delete => "Delete",
            Self::Fit => "Fit",
            Self::Actual => "100%",
            Self::Back => "Back",
            Self::Prev => "Previous",
            Self::Next => "Next",
            Self::Settings => "Settings",
            Self::Install => "Install update",
            Self::Reset => "Remove all edits",
            Self::Share => "Share",
            Self::DeleteShare => "Delete shared link",
            Self::MakePermanent => "Make edits permanent",
        }
    }
}
#[derive(Default)]
pub struct Grid {
    pub items: Vec<Item>,
    pub selected: usize,
    pub hover: Option<usize>,
    pub cards: Vec<Area>,
    pub headings: Vec<(usize, i32)>,
    pub cols: usize,
    pub offset: i32,
    pub max: i32,
    pub viewport: Area,
    pub dpi: u32,
    pub search_bar: bool,
}
impl Grid {
    pub fn dp(&self, v: i32) -> i32 {
        scaled(v, self.dpi)
    }
    pub fn key(&self) -> Option<Key> {
        self.items.get(self.selected).map(|i| i.key)
    }
    pub fn update(&mut self, keys: Vec<Key>) {
        let current = self.key();
        let today = day(local_time(utc_now()).unwrap_or_default());
        self.items = keys.into_iter().map(|k| Item::new(k, today)).collect();
        self.selected = self
            .items
            .iter()
            .position(|i| Some(i.key) == current)
            .unwrap_or(self.selected.min(self.items.len().saturating_sub(1)));
        self.hover = None;
        self.layout(self.viewport.w, self.viewport.bottom(), self.dpi.max(96));
    }
    pub fn layout(&mut self, width: i32, height: i32, dpi: u32) {
        self.dpi = dpi;
        let d = |v| scaled(v, dpi);
        let top = if self.search_bar { d(120) } else { d(72) };
        self.viewport = Area::new(0, top, width, (height - top).max(1));
        self.cards.clear();
        self.headings.clear();
        let gap = d(16);
        let left = d(24);
        self.cols = ((width - left * 2 + gap) / (d(216) + gap)).max(1) as usize;
        let w = ((width - left * 2 + gap) / self.cols as i32 - gap).max(1);
        let h = (w * 9 / 16) + d(48);
        let mut y = self.viewport.y;
        let mut col = 0;
        for (i, item) in self.items.iter().enumerate() {
            if i == 0 || self.items[i - 1].date != item.date {
                if i > 0 && col != 0 {
                    y += h + gap
                }
                self.headings.push((i, y + d(12)));
                y += d(52);
                col = 0;
            }
            self.cards.push(Area::new(left + col * (w + gap), y, w, h));
            col += 1;
            if col == self.cols as i32 {
                y += h + gap;
                col = 0;
            }
        }
        self.max = self
            .cards
            .last()
            .map_or(0, |r| (r.bottom() + left - height).max(0));
        self.offset = self.offset.clamp(0, self.max);
    }
    pub fn visible(&self) -> impl Iterator<Item = (usize, Area)> + '_ {
        let start = self
            .cards
            .partition_point(|r| r.bottom() <= self.viewport.y + self.offset);
        self.cards
            .iter()
            .enumerate()
            .skip(start)
            .map(|(i, r)| (i, r.offset(0, -self.offset)))
            .take_while(|(_, r)| r.y < self.viewport.bottom())
    }
    pub fn hit(&self, p: (i32, i32)) -> Option<usize> {
        if !self.viewport.contains(p) {
            return None;
        }
        self.visible().find_map(|(i, r)| r.contains(p).then_some(i))
    }
    pub fn select(&mut self, n: usize) {
        self.selected = n.min(self.items.len().saturating_sub(1));
        if let Some(r) = self.cards.get(self.selected) {
            let low = r.bottom() - self.viewport.bottom() + self.dp(8);
            let high = r.y - self.viewport.y - self.dp(8);
            self.offset = self.offset.max(low).min(high).clamp(0, self.max);
        }
    }
    pub fn compact(&self) -> bool {
        self.viewport.w < self.dp(1200)
    }
    pub fn second_row(&self) -> bool {
        self.viewport.w < self.dp(900)
    }
    pub fn grid_compact(&self, has_update: bool) -> bool {
        !self.items.is_empty() && self.viewport.w < self.dp(if has_update { 880 } else { 760 })
    }
    pub fn install_button(&self) -> Option<(Area, String)> {
        let label = crate::update::status().button()?;
        let left = self.dp(270);
        let reserve = if self.items.is_empty() {
            self.dp(24)
        } else if self.grid_compact(true) {
            self.dp(200)
        } else {
            self.dp(488)
        };
        let width = (self.viewport.w - reserve - left).min(self.dp(176));
        (width >= self.dp(108)).then_some((Area::new(left, self.dp(18), width, self.dp(36)), label))
    }
    pub fn canvas_viewport(&self) -> Area {
        let top = self.dp(72);
        Area::new(
            0,
            top,
            self.viewport.w,
            (self.viewport.bottom() - top).max(1),
        )
    }
    pub fn search_box(&self) -> Area {
        let d = |n| self.dp(n);
        let avail = (self.viewport.w - d(48)).max(d(160));
        let w = (avail - d(220)).clamp(d(180).min(avail), d(380));
        Area::new(d(24), d(80), w, d(32))
    }
    pub fn search_clear_box(&self) -> Area {
        let d = |n| self.dp(n);
        let r = self.search_box();
        Area::new(r.right() - d(28), r.y + d(4), d(24), r.h - d(8))
    }
    pub fn gear(&self) -> Area {
        Area::new(self.dp(226), self.dp(18), self.dp(36), self.dp(36))
    }
    #[cfg(test)]
    pub fn buttons(&self, single: bool) -> Vec<(Action, Area)> {
        self.buttons_with_share(single, false, false)
    }
    pub fn buttons_with_share(
        &self,
        single: bool,
        share_enabled: bool,
        has_active_share: bool,
    ) -> Vec<(Action, Area)> {
        use Action::*;
        let d = |n| self.dp(n);
        let end = self.viewport.w - d(24);
        let mut buttons = vec![
            (Copy, Area::new(end - d(452), d(18), d(124), d(36))),
            (CopyPath, Area::new(end - d(320), d(18), d(116), d(36))),
            (Save, Area::new(end - d(196), d(18), d(100), d(36))),
            (Delete, Area::new(end - d(88), d(18), d(88), d(36))),
        ];
        if single {
            for (_, r) in &mut buttons {
                r.y = d(16);
                r.h = d(40);
            }
        }
        if single && self.compact() {
            for (i, (_, r)) in buttons.iter_mut().enumerate() {
                *r = Area::new(end - d(184 - 48 * i as i32), d(16), d(40), d(40));
            }
        } else if !single && self.grid_compact(crate::update::status().button().is_some()) {
            for (i, (_, r)) in buttons.iter_mut().enumerate() {
                *r = Area::new(end - d(168 - 44 * i as i32), d(18), d(36), d(36));
            }
        }
        if single {
            let x = self.viewport.w / 2;
            let y = self.viewport.bottom() - d(52);
            buttons.extend([
                (Back, Area::new(d(24), d(16), d(40), d(40))),
                (Prev, Area::new(x - d(132), y, d(40), d(36))),
                (Fit, Area::new(x - d(68), y, d(64), d(36))),
                (Actual, Area::new(x + d(4), y, d(64), d(36))),
                (Next, Area::new(x + d(92), y, d(40), d(36))),
            ]);
            let right_limit = x + d(140);
            if has_active_share && end - d(108) >= right_limit {
                buttons.push((DeleteShare, Area::new(end - d(108), y, d(108), d(36))));
                if share_enabled && end - d(196) >= right_limit {
                    buttons.push((Share, Area::new(end - d(196), y, d(80), d(36))));
                }
            } else if share_enabled && end - d(88) >= right_limit {
                buttons.push((Share, Area::new(end - d(88), y, d(88), d(36))));
            }
        }
        buttons
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(n: u64) -> Key {
        Key {
            ticks: utc_now() - n * 600000000,
            width: 1600,
            height: 900,
        }
    }
    #[test]
    fn grid_scales_and_virtualizes() {
        let _status = crate::update::set_status_for_test(Default::default());
        for dpi in [96, 120, 144, 192] {
            for count in [0, 1, 1000] {
                let mut g = Grid::default();
                g.layout(scaled(1040, dpi), scaled(700, dpi), dpi);
                g.update((0..count).map(key).collect());
                assert_eq!(g.cols, 4);
                assert_eq!(g.cards.len(), count as usize);
                assert!(g.visible().count() <= 16);
                assert!(
                    g.cards
                        .iter()
                        .all(|r| r.x >= 0 && r.right() <= g.viewport.w)
                );
                if count > 0 {
                    g.select(count as usize - 1);
                    let r = g.visible().last().unwrap().1;
                    assert_eq!(g.hit((r.x + 2, r.y + 2)), Some(g.selected));
                }
                let b = g.buttons(false);
                assert!(b.windows(2).all(|p| p[0].1.right() < p[1].1.x));
            }
        }
    }
    #[test]
    fn live_insert_preserves_selection() {
        let mut g = Grid::default();
        let a = key(1);
        let b = key(2);
        g.update(vec![a, b]);
        g.select(1);
        g.update(vec![key(0), a, b]);
        assert_eq!(g.key(), Some(b));
        assert_eq!(g.selected, 2);
    }
    #[test]
    fn install_button_fits_narrow_history_window() {
        let _status = crate::update::set_status_for_test(crate::update::Status {
            version: "0.9.1".into(),
            ..Default::default()
        });
        for dpi in [96, 120, 144, 192] {
            for width in [584, 600, 700, 900] {
                for count in [0, 3] {
                    let mut g = Grid::default();
                    g.layout(scaled(width, dpi), scaled(500, dpi), dpi);
                    g.update((0..count).map(key).collect());
                    let (area, label) = g
                        .install_button()
                        .unwrap_or_else(|| panic!("update button fits at width={width} dpi={dpi}"));
                    assert_eq!(label, "Update to 0.9.1");
                    assert!(area.x > g.gear().right());
                    if count > 0 {
                        let buttons = g.buttons(false);
                        assert!(area.right() < buttons[0].1.x);
                        assert!(buttons.windows(2).all(|p| p[0].1.right() < p[1].1.x));
                    } else {
                        assert!(area.right() <= g.viewport.w);
                    }
                }
            }
        }
    }

    #[test]
    fn copy_image_and_copy_path_buttons_fit_at_min_size_and_all_scales() {
        let _status = crate::update::set_status_for_test(Default::default());
        let overlap = |a: Area, b: Area| {
            a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
        };
        assert_eq!(Action::Copy.button_label(), "Copy image");
        assert_eq!(Action::Copy.accessible_name(), "Copy image");
        assert_eq!(Action::CopyPath.button_label(), "Copy path");
        assert_eq!(Action::CopyPath.accessible_name(), "Copy path");
        assert_eq!(Action::Save.button_label(), "Save as");
        assert_eq!(Action::Save.accessible_name(), "Save as");
        assert_eq!(Action::Delete.button_label(), "Delete");
        assert_eq!(Action::Delete.accessible_name(), "Delete");

        for dpi in [96, 120, 144, 192] {
            for width in [584, 600, 700, 760, 880, 900, 1040, 1200, 1440] {
                for single in [false, true] {
                    let w = scaled(width, dpi);
                    let h = scaled(420, dpi);
                    let mut g = Grid::default();
                    g.layout(w, h, dpi);
                    g.update(vec![key(1), key(2)]);
                    let buttons = g.buttons(single);
                    assert_eq!(
                        &buttons[..4].iter().map(|(a, _)| *a).collect::<Vec<_>>(),
                        &[Action::Copy, Action::CopyPath, Action::Save, Action::Delete],
                        "dpi={dpi} width={width} single={single}"
                    );
                    for (i, (act, r)) in buttons.iter().enumerate() {
                        assert!(
                            r.x >= 0
                                && r.y >= 0
                                && r.right() <= w
                                && r.bottom() <= h
                                && r.w > 0
                                && r.h > 0,
                            "button {act:?} out of bounds at dpi={dpi} width={width} single={single}: {r:?} in {w}x{h}"
                        );
                        for (j, (other_act, other)) in buttons.iter().enumerate() {
                            if i != j {
                                assert!(
                                    !overlap(*r, *other),
                                    "buttons {act:?} and {other_act:?} overlap at dpi={dpi} width={width} single={single}"
                                );
                            }
                        }
                        if !single {
                            assert!(
                                !overlap(*r, g.gear()),
                                "button {act:?} overlaps gear at dpi={dpi} width={width}"
                            );
                        }
                    }
                    // Verify top-right action order strictly left-to-right.
                    assert!(buttons[..4].windows(2).all(|p| p[0].1.right() < p[1].1.x));
                }
            }
        }
    }

    #[test]
    fn labeled_copy_buttons_fit_rendered_text_at_all_scales() {
        let _status = crate::update::set_status_for_test(Default::default());
        use crate::library::paint::Surface;
        for dpi in [96, 120, 144, 192] {
            let mut g = Grid::default();
            g.layout(scaled(1240, dpi), scaled(720, dpi), dpi);
            g.update(vec![key(1)]);
            let mut surf = Surface::new(scaled(400, dpi), scaled(80, dpi)).unwrap();
            let icon_sz = g.dp(20);
            let gap = g.dp(8);
            for (action, r) in &g.buttons(false)[..4] {
                let label = action.button_label();
                let (tw, _) = surf.extent(label, g.dp(13), 600).unwrap();
                let needed = icon_sz + gap + tw + 2;
                assert!(
                    needed <= r.w,
                    "label '{label}' needs {needed} px > button width {} px at dpi={dpi}",
                    r.w
                );
            }
        }
    }
}

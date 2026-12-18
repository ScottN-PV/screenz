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
        self.viewport = Area::new(0, d(72), width, (height - d(72)).max(1));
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
        self.viewport.w < self.dp(1040)
    }
    pub fn second_row(&self) -> bool {
        self.viewport.w < self.dp(900)
    }
    pub fn grid_compact(&self, has_update: bool) -> bool {
        has_update && !self.items.is_empty() && self.viewport.w < self.dp(720)
    }
    pub fn install_button(&self) -> Option<(Area, String)> {
        let label = crate::update::status().button()?;
        let left = self.dp(274);
        let reserve = if self.items.is_empty() {
            self.dp(24)
        } else if self.grid_compact(true) {
            self.dp(160)
        } else {
            self.dp(336)
        };
        let width = (self.viewport.w - reserve - left).min(self.dp(176));
        (width >= self.dp(108)).then_some((Area::new(left, self.dp(18), width, self.dp(36)), label))
    }
    pub fn gear(&self) -> Area {
        Area::new(self.dp(226), self.dp(18), self.dp(36), self.dp(36))
    }
    pub fn buttons(&self, single: bool) -> Vec<(Action, Area)> {
        use Action::*;
        let d = |n| self.dp(n);
        let end = self.viewport.w - d(24);
        let mut buttons = vec![
            (Copy, Area::new(end - d(300), d(18), d(92), d(36))),
            (Save, Area::new(end - d(200), d(18), d(104), d(36))),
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
                *r = Area::new(end - d(136 - 48 * i as i32), d(16), d(40), d(40));
            }
        } else if !single && self.grid_compact(crate::update::status().button().is_some()) {
            for (i, (_, r)) in buttons.iter_mut().enumerate() {
                *r = Area::new(end - d(124 - 44 * i as i32), d(18), d(36), d(36));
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
        for dpi in [96, 120, 144] {
            for width in [600, 700, 900] {
                for count in [0, 3] {
                    let mut g = Grid::default();
                    g.layout(scaled(width, dpi), scaled(500, dpi), dpi);
                    g.update((0..count).map(key).collect());
                    let (area, label) = g.install_button().expect("update button fits");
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
}

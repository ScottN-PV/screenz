use crate::geometry::{Anchor, Edge, TabSize};
use crate::sound::Sound;
use std::{fs, io, path::PathBuf};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub widget: bool,
    pub widget_strip: bool,
    pub zones: [bool; 3],
    pub hotkeys: bool,
    pub scroll_key: String,
    pub editor_key: String,
    pub updates: bool,
    pub tray: bool,
    pub tray_click: usize,
    pub pinned: usize,
    pub after: After,
    pub history: bool,
    pub history_search: bool,
    pub history_error: bool,
    pub retention: bool,
    pub limits: crate::history::Limits,
    pub sound: Sound,
    pub sound_volume: u8,
    pub colors: Colors,
    pub anchor: Anchor,
    pub hotkey: String,
    pub size: TabSize,
    pub share: crate::share::ShareConfig,
    pub mcp_enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub body: [u8; 3],
    pub region: [u8; 3],
    pub scroll: [u8; 3],
    pub scroll_symbol: [u8; 3],
}
const OLD_REGION: [u8; 3] = [0x2f, 0x6f, 0xe4];
const OLD_SCROLL: [u8; 3] = [0x0f, 0xa3, 0xa3];
const OLD_SCROLL_SYMBOL: [u8; 3] = [0xff, 0xff, 0xff];
const PALETTE_VERSION: &str = "2";

impl Default for Colors {
    fn default() -> Self {
        Self {
            body: [0x0f, 0x22, 0x38],
            region: [0x5c, 0xbc, 0xde],
            scroll: [0x78, 0xac, 0x19],
            scroll_symbol: [0x0f, 0x22, 0x38],
        }
    }
}

fn color(value: &str) -> Option<[u8; 3]> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn sanitize_line(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct After {
    pub copy_path: bool,
    pub editor: bool,
    pub file: bool,
    pub folder: PathBuf,
    pub jpg: bool,
}
impl After {
    pub fn directory(&self) -> io::Result<PathBuf> {
        if !self.folder.as_os_str().is_empty() {
            return Ok(self.folder.clone());
        }
        Ok(
            PathBuf::from(std::env::var_os("USERPROFILE").ok_or(io::ErrorKind::NotFound)?)
                .join("Pictures")
                .join(crate::identity::NAME),
        )
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            widget: true,
            widget_strip: true,
            zones: [true, true, false],
            hotkeys: true,
            scroll_key: String::new(),
            editor_key: String::new(),
            updates: true,
            tray: true,
            tray_click: 2,
            pinned: 2,
            after: After::default(),
            anchor: Anchor::default(),
            size: TabSize::default(),
            colors: Colors::default(),
            history: true,
            history_search: true,
            history_error: false,
            retention: true,
            limits: Default::default(),
            sound: Sound::default(),
            sound_volume: 60,
            hotkey: "Alt+Shift+1".into(),
            share: crate::share::ShareConfig::default(),
            mcp_enabled: false,
        }
    }
}

pub fn path(root: &str, file: &str) -> io::Result<PathBuf> {
    let mut dir = PathBuf::from(
        std::env::var_os(root).ok_or_else(|| io::Error::other(format!("{root} missing")))?,
    );
    dir.push(crate::identity::NAME);
    fs::create_dir_all(&dir)?;
    Ok(dir.join(file))
}

pub fn shortcut(text: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let upper = text.to_ascii_uppercase();
    let mut parts = upper.split('+').map(str::trim);
    let key = parts.next_back()?;
    let vk = if key == "PRTSCN" {
        u32::from(VK_SNAPSHOT.0)
    } else if let Some(n) = key.strip_prefix("NUMPAD") {
        96 + n.parse::<u32>().ok().filter(|&v| v <= 9)?
    } else if let Some(code) = key.strip_prefix("VK") {
        code.parse::<u32>().ok().filter(|n| (1..=254).contains(n))?
    } else if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        u32::from(key.as_bytes()[0])
    } else {
        u32::from(VK_F1.0)
            + key
                .strip_prefix('F')?
                .parse::<u32>()
                .ok()?
                .checked_sub(1)
                .filter(|n| *n < 24)?
    };
    let mut mods = MOD_NOREPEAT;
    for part in parts {
        let flag = match part {
            "ALT" => MOD_ALT,
            "CTRL" => MOD_CONTROL,
            "SHIFT" => MOD_SHIFT,
            "WIN" => MOD_WIN,
            _ => return None,
        };
        if mods.contains(flag) {
            return None;
        }
        mods |= flag;
    }
    (mods != MOD_NOREPEAT || vk == u32::from(VK_SNAPSHOT.0) || (112..=135).contains(&vk))
        .then_some((mods, vk))
}

impl Config {
    /// Loads `config.txt` and reports `true` only when no settings file existed before this call
    /// (first install on a computer with no existing Screenz settings).
    pub fn load_with_first_run() -> (Self, bool) {
        match path("APPDATA", "config.txt") {
            Ok(file) => Self::read_with_first_run(&file),
            Err(e) => (Self::unreadable(e), false),
        }
    }
    pub(crate) fn read_with_first_run(file: &std::path::Path) -> (Self, bool) {
        let existed = fs::symlink_metadata(file).is_ok()
            || matches!(
                fs::symlink_metadata(file),
                Err(ref e) if e.kind() != io::ErrorKind::NotFound
            );
        let config = Self::read(file);
        // Only treat this start as first-run when config.txt was actually created on disk;
        // if writing config.txt failed, do not reopen Welcome on every future start.
        let created = !existed && fs::symlink_metadata(file).is_ok();
        let first = created && !config.history_error;
        (config, first)
    }
    fn unreadable(e: io::Error) -> Self {
        crate::log::recovered(format!(
            "config unreadable, history and retention disabled: {e}"
        ));
        Self {
            history: false,
            history_error: true,
            retention: false,
            ..Self::default()
        }
    }
    pub(crate) fn read(file: &std::path::Path) -> Self {
        match fs::read_to_string(file) {
            Ok(text) if Self::damaged(&text) => Self::unreadable(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty config or NUL byte",
            )),
            Ok(text) => {
                let (config, migration) = Self::parse_raw(&text);
                if let Some(migrated) = migration
                    && config.retention
                    && !config.history_error
                {
                    let mut updates = Vec::new();
                    if migrated[0] {
                        updates.push(("region_color", hex(config.colors.region)));
                    }
                    if migrated[1] {
                        updates.push(("scroll_color", hex(config.colors.scroll)));
                    }
                    if migrated[2] {
                        updates.push(("scroll_symbol_color", hex(config.colors.scroll_symbol)));
                    }
                    updates.push(("widget_palette", PALETTE_VERSION.into()));
                    let merged = config.merge(&text, &updates);
                    if let Err(e) = Self::commit(file, merged, true) {
                        crate::log::recovered(format!("config palette migration: {e}"));
                    }
                }
                config
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let defaults = Self::default();
                if let Err(e) = defaults.write(file) {
                    crate::log::recovered(format!("config creation: {e}"))
                }
                defaults
            }
            Err(e) => Self::unreadable(e),
        }
    }
    pub(crate) fn parse(text: &str) -> Self {
        Self::parse_raw(text).0
    }
    fn parse_raw(text: &str) -> (Self, Option<[bool; 3]>) {
        let mut config = Self::default();
        let mut palette_done = false;
        let mut saw_color = [false; 3];
        for line in text
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (k, v) = line
                .split_once('=')
                .unwrap_or_else(|| (line.split_whitespace().next().unwrap_or(""), ""));
            let v = v.trim();
            let dimension = |fallback, min, max| {
                v.parse::<i32>()
                    .map(|n| n.clamp(min, max))
                    .unwrap_or(fallback)
            };
            let defaults = TabSize::default();
            match k.trim() {
                "history" => match v {
                    "on" => config.history = true,
                    "off" => config.history = false,
                    _ => config.history_error = true,
                },
                "history_search" => config.history_search = v != "off",
                "history_max_items" | "history_max_mb" => {
                    let count = k.trim() == "history_max_items";
                    let limit = v
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .map(|n| if count { n } else { n.saturating_mul(1 << 20) });
                    match limit {
                        Some(n) if count => config.limits.items = n,
                        Some(n) => config.limits.bytes = n,
                        None => config.retention = false,
                    }
                }
                "sound" => config.sound = Sound::parse(v),
                "sound_volume" => {
                    config.sound_volume = v.parse::<u8>().ok().filter(|v| *v <= 100).unwrap_or(60)
                }
                "tab_width" => config.size.width = dimension(defaults.width, 96, 320),
                "depth" => config.size.depth = dimension(defaults.depth, 18, 64),
                "body_color" => config.colors.body = color(v).unwrap_or(Colors::default().body),
                "region_color" => {
                    if let Some(c) = color(v) {
                        config.colors.region = c;
                        saw_color[0] = true;
                    } else {
                        config.colors.region = Colors::default().region;
                    }
                }
                "scroll_color" => {
                    if let Some(c) = color(v) {
                        config.colors.scroll = c;
                        saw_color[1] = true;
                    } else {
                        config.colors.scroll = Colors::default().scroll;
                    }
                }
                "scroll_symbol_color" => {
                    if let Some(c) = color(v) {
                        config.colors.scroll_symbol = c;
                        saw_color[2] = true;
                    } else {
                        config.colors.scroll_symbol = Colors::default().scroll_symbol;
                    }
                }
                "widget_palette" => palette_done = v == PALETTE_VERSION,
                "edge" => {
                    if let Some(edge) = Edge::ALL
                        .into_iter()
                        .find(|e| format!("{e:?}").eq_ignore_ascii_case(v))
                    {
                        config.anchor.edge = edge
                    }
                }
                "position" => {
                    if let Some(n) = v.parse::<u32>().ok().filter(|p| *p <= 10000) {
                        config.anchor.position = n
                    }
                }
                "display" => config.anchor.display = v.into(),
                "widget" => config.widget = v != "off",
                "widget_strip" => config.widget_strip = v != "off",
                "widget_region" => config.zones[0] = v != "off",
                "widget_scroll" => config.zones[1] = v != "off",
                "widget_editor" => config.zones[2] = v == "on",
                "hotkeys" => config.hotkeys = v != "off",
                "updates" => config.updates = v != "off",
                "tray" => config.tray = v != "off",
                "taskbar_click" => {
                    config.pinned = match v {
                        "region" => 0,
                        "scroll" => 1,
                        _ => 2,
                    }
                }
                "tray_click" => {
                    config.tray_click = match v {
                        "region" => 0,
                        "scroll" => 1,
                        _ => 2,
                    }
                }
                "after_copy_path" => config.after.copy_path = v == "on",
                "after_editor" => config.after.editor = v == "on",
                "after_file" => config.after.file = v == "on",
                "save_folder" => config.after.folder = v.into(),
                "save_format" => config.after.jpg = v == "jpg",
                "scroll_hotkey" if shortcut(v).is_some() || v.is_empty() => {
                    config.scroll_key = v.into()
                }
                "editor_hotkey" if shortcut(v).is_some() || v.is_empty() => {
                    config.editor_key = v.into()
                }
                "hotkey" if v.is_empty() || shortcut(v).is_some() => config.hotkey = v.into(),
                "share_enabled" => config.share.enabled = v == "on",
                "share_endpoint" => config.share.endpoint = sanitize_line(v),
                "share_region" => {
                    let s = sanitize_line(v);
                    config.share.region = if s.is_empty() { "auto".into() } else { s };
                }
                "share_bucket" => config.share.bucket = sanitize_line(v),
                "share_prefix" => config.share.prefix = sanitize_line(v),
                "share_path_style" => config.share.path_style = v != "off",
                "share_public_url" => config.share.public_url = sanitize_line(v),
                "share_viewer_html" => config.share.viewer_html = v != "off",
                "share_footer" => config.share.footer = v != "off",
                "share_capture_and_share" => config.share.capture_and_share = v == "on",
                "share_capture_hotkey" if v.is_empty() || shortcut(v).is_some() => {
                    config.share.capture_share_key = v.into()
                }
                "share_confirmed_endpoint" => config.share.confirmed_endpoint = sanitize_line(v),
                "share_confirmed_bucket" => config.share.confirmed_bucket = sanitize_line(v),
                "share_auto_confirmed_endpoint" => {
                    config.share.auto_share_confirmed_endpoint = sanitize_line(v)
                }
                "share_auto_confirmed_bucket" => {
                    config.share.auto_share_confirmed_bucket = sanitize_line(v)
                }
                "mcp_enabled" => {}
                _ => {}
            }
        }
        config.mcp_enabled = screenz_core::parse_mcp_enabled(text);
        let migration = if !palette_done {
            let defaults = Colors::default();
            let mut migrated = [false; 3];
            if saw_color[0] && config.colors.region == OLD_REGION {
                config.colors.region = defaults.region;
                migrated[0] = true;
            }
            if saw_color[1] && config.colors.scroll == OLD_SCROLL {
                config.colors.scroll = defaults.scroll;
                migrated[1] = true;
            }
            if migrated[1] && saw_color[2] && config.colors.scroll_symbol == OLD_SCROLL_SYMBOL {
                config.colors.scroll_symbol = defaults.scroll_symbol;
                migrated[2] = true;
            }
            Some(migrated)
        } else {
            None
        };
        if config.history_error {
            config.history = false;
            config.retention = false;
            crate::log::recovered("invalid history setting, history disabled".into());
        }
        if !config.retention {
            crate::log::recovered("unsafe configuration, history retention disabled".into());
        }
        (config, migration)
    }
    pub fn save(&self) -> io::Result<()> {
        self.write(&path("APPDATA", "config.txt")?)
    }
    pub fn needs_repair(path: &std::path::Path) -> bool {
        match fs::read_to_string(path) {
            Ok(t) => Self::damaged(&t) || !Self::parse(&t).retention,
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        }
    }
    fn damaged(text: &str) -> bool {
        text.trim_start_matches('\u{feff}').trim().is_empty() || text.contains('\0')
    }
    fn update_anchor(&self, text: &str) -> String {
        self.merge(text, &self.values()[..3])
    }
    pub fn keys(&self) -> [&str; 3] {
        [&self.hotkey, &self.scroll_key, &self.editor_key]
    }
    fn values(&self) -> Vec<(&'static str, String)> {
        let flag = |v| String::from(if v { "on" } else { "off" });
        vec![
            ("edge", format!("{:?}", self.anchor.edge)),
            ("position", self.anchor.position.to_string()),
            ("display", self.anchor.display.clone()),
            ("widget", flag(self.widget)),
            ("widget_strip", flag(self.widget_strip)),
            ("widget_region", flag(self.zones[0])),
            ("widget_scroll", flag(self.zones[1])),
            ("widget_editor", flag(self.zones[2])),
            ("hotkeys", flag(self.hotkeys)),
            ("hotkey", self.hotkey.clone()),
            ("scroll_hotkey", self.scroll_key.clone()),
            ("editor_hotkey", self.editor_key.clone()),
            ("updates", flag(self.updates)),
            ("tray", flag(self.tray)),
            (
                "taskbar_click",
                ["region", "scroll", "editor"][self.pinned].into(),
            ),
            (
                "tray_click",
                ["region", "scroll", "editor"][self.tray_click].into(),
            ),
            ("after_copy_path", flag(self.after.copy_path)),
            ("after_editor", flag(self.after.editor)),
            ("after_file", flag(self.after.file)),
            ("save_folder", self.after.folder.to_string_lossy().into()),
            (
                "save_format",
                if self.after.jpg { "jpg" } else { "png" }.into(),
            ),
            ("tab_width", self.size.width.to_string()),
            ("depth", self.size.depth.to_string()),
            ("body_color", hex(self.colors.body)),
            ("region_color", hex(self.colors.region)),
            ("scroll_color", hex(self.colors.scroll)),
            ("scroll_symbol_color", hex(self.colors.scroll_symbol)),
            ("widget_palette", PALETTE_VERSION.into()),
            ("sound", self.sound.name().into()),
            ("sound_volume", self.sound_volume.to_string()),
            ("history", flag(self.history)),
            ("history_search", flag(self.history_search)),
            ("history_max_items", self.limits.items.to_string()),
            (
                "history_max_mb",
                self.limits.bytes.div_ceil(1 << 20).to_string(),
            ),
            ("share_enabled", flag(self.share.enabled)),
            ("share_endpoint", sanitize_line(&self.share.endpoint)),
            ("share_region", sanitize_line(&self.share.region)),
            ("share_bucket", sanitize_line(&self.share.bucket)),
            ("share_prefix", sanitize_line(&self.share.prefix)),
            ("share_path_style", flag(self.share.path_style)),
            ("share_public_url", sanitize_line(&self.share.public_url)),
            ("share_viewer_html", flag(self.share.viewer_html)),
            ("share_footer", flag(self.share.footer)),
            (
                "share_capture_and_share",
                flag(self.share.capture_and_share),
            ),
            ("share_capture_hotkey", self.share.capture_share_key.clone()),
            (
                "share_confirmed_endpoint",
                sanitize_line(&self.share.confirmed_endpoint),
            ),
            (
                "share_confirmed_bucket",
                sanitize_line(&self.share.confirmed_bucket),
            ),
            (
                "share_auto_confirmed_endpoint",
                sanitize_line(&self.share.auto_share_confirmed_endpoint),
            ),
            (
                "share_auto_confirmed_bucket",
                sanitize_line(&self.share.auto_share_confirmed_bucket),
            ),
            ("mcp_enabled", flag(self.mcp_enabled)),
        ]
    }
    pub fn persist(&self, file: &std::path::Path, old: &Self, restore: bool) -> io::Result<()> {
        let (text, replace) = match fs::read_to_string(file) {
            Ok(t) if !Self::damaged(&t) => (t, true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (String::new(), false),
            Ok(t) if restore => (t.replace('\0', ""), true),
            Err(e) if restore && e.kind() == io::ErrorKind::InvalidData => (String::new(), true),
            _ => {
                return Err(io::Error::other(
                    "Restore defaults on the History page first",
                ));
            }
        };
        let policy = restore
            || !replace
            || self.history != old.history
            || self.limits != old.limits
            || self.retention != old.retention;
        let prior = old.values();
        let colors_changed = self.colors != old.colors;
        let values = self
            .values()
            .into_iter()
            .filter(|pair| {
                restore
                    || !replace
                    || !prior.contains(pair)
                    || policy && pair.0.starts_with("history")
                    || colors_changed && pair.0 == "widget_palette"
            })
            .collect::<Vec<_>>();
        let output = if replace {
            self.merge(&text, &values)
        } else {
            self.complete_text()
        };
        let persisted = Self::parse(&output);
        if policy
            && (persisted.history != self.history
                || persisted.retention != self.retention
                || persisted.history_error != self.history_error
                || (self.retention && persisted.limits != self.limits))
        {
            return Err(io::Error::other("Invalid history setting"));
        }
        Self::commit(file, output, replace)
    }
    fn merge(&self, text: &str, values: &[(&str, String)]) -> String {
        let mut found = vec![false; values.len()];
        let mut out = String::new();
        if text.starts_with('\u{feff}') {
            out.push('\u{feff}');
        }
        for line in text.trim_start_matches('\u{feff}').split_inclusive('\n') {
            let k = line.split_once('=').map_or_else(
                || line.split_whitespace().next().unwrap_or_default(),
                |v| v.0,
            );
            if let Some(i) = values.iter().position(|(name, _)| *name == k.trim()) {
                found[i] = true;
                out.push_str(k);
                out.push('=');
                out.push_str(&values[i].1);
                out.push_str(&line[line.trim_end_matches(['\r', '\n']).len()..]);
            } else {
                out.push_str(line);
            }
        }
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        for (i, (name, value)) in values.iter().enumerate() {
            if !found[i] {
                if !out.ends_with('\n') {
                    out.push_str(newline);
                }
                out.push_str(&format!("{name}={value}{newline}"));
            }
        }
        out
    }
    fn complete_text(&self) -> String {
        let mut values = self.values();
        if !self.retention {
            // Preserve the safety latch when a damaged file disappears before repair.
            let key = if self.history_error {
                "history"
            } else {
                "history_max_items"
            };
            if let Some((_, value)) = values.iter_mut().find(|(name, _)| *name == key) {
                *value = "invalid".into();
            }
        }
        self.merge("", &values)
    }
    fn write(&self, file: &std::path::Path) -> io::Result<()> {
        let (text, replace) = match fs::read_to_string(file) {
            Ok(t) if Self::damaged(&t) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "preserving damaged config",
                ));
            }
            Ok(t) => (self.update_anchor(&t), true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (self.complete_text(), false),
            Err(e) => return Err(e),
        };
        Self::commit(file, text, replace)
    }
    fn commit(file: &std::path::Path, text: String, replace: bool) -> io::Result<()> {
        let tmp = file.with_file_name(format!(
            ".screenz-config-{}-{}.tmp",
            std::process::id(),
            crate::history::files::utc_now()
        ));
        crate::history::files::atomic_write(&tmp, file, text.as_bytes(), replace)
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }
}

#[test]
fn live_options_preserve_unknown_lines_and_restore_damage() {
    let tmp = crate::history::files::Temp::new();
    let file = tmp.0.join("settings");
    fs::write(&file, "# note\r\nother=42\r\nhistory=oops\r\n").unwrap();
    let mut c = Config::read(&file);
    assert!(c.history_error);
    let defaults = Config::default();
    defaults.persist(&file, &c, true).unwrap();
    assert_eq!(Config::read(&file), defaults);
    c = defaults.clone();
    c.zones = [false, true, true];
    c.hotkey.clear();
    c.editor_key = "PrtScn".into();
    c.after.file = true;
    c.after.jpg = true;
    c.tray_click = 1;
    c.persist(&file, &defaults, false).unwrap();
    assert_eq!(Config::read(&file), c);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .starts_with("# note\r\nother=42\r\n")
    );
    fs::write(&file, "# preserve\nother=42\0\nhistory=bad\n").unwrap();
    defaults.persist(&file, &c, true).unwrap();
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .starts_with("# preserve\nother=42\n")
    );
    assert_eq!(Config::read(&file), defaults);
    assert!(shortcut("A").is_none());
    assert!(shortcut("F24").is_some());
    assert!(shortcut("PrtScn").is_some());
}
/// Choose `#0f2238` or `#ffffff` for the scrolling icon symbol based on higher WCAG contrast.
pub fn contrast_symbol(bg: [u8; 3]) -> [u8; 3] {
    let rel = |rgb: [u8; 3]| {
        let lin = |c: u8| {
            let v = f64::from(c) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
    };
    let ratio = |a: f64, b: f64| {
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    };
    let dark = [0x0f, 0x22, 0x38];
    let white = [0xff, 0xff, 0xff];
    let l_bg = rel(bg);
    if ratio(l_bg, rel(dark)) >= ratio(l_bg, rel(white)) {
        dark
    } else {
        white
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_enabled_defaults_off_and_preserves_old_configs() {
        assert!(!Config::default().mcp_enabled);
        // Old config without mcp_enabled loads unchanged with mcp_enabled=false.
        let old = Config::parse("edge=Top\nhistory=on\nsound=pop\n");
        assert!(!old.mcp_enabled);
        assert!(old.history);

        assert!(Config::parse("mcp_enabled=on\n").mcp_enabled);
        for off in ["off", "true", "1", "invalid", ""] {
            assert!(!Config::parse(&format!("mcp_enabled={off}\n")).mcp_enabled);
        }
        // Bare `mcp_enabled` line after `mcp_enabled=on` must read as off (shared rule).
        assert!(!Config::parse("mcp_enabled=on\nmcp_enabled\n").mcp_enabled);
        assert!(Config::parse("\u{feff}  mcp_enabled = on \r\n").mcp_enabled);
        assert!(!Config::parse("mcp_enabled=on\n\0").mcp_enabled);
        let oversize = format!(
            "mcp_enabled=on\n{}",
            "#".repeat(screenz_core::MAX_MCP_CONFIG_BYTES)
        );
        assert!(!Config::parse(&oversize).mcp_enabled);

        let tmp = crate::history::files::Temp::new();
        let file = tmp.0.join("config.txt");
        fs::write(&file, "# old\nhistory=on\n").unwrap();
        let loaded = Config::read(&file);
        assert!(!loaded.mcp_enabled);

        let mut next = loaded.clone();
        next.mcp_enabled = true;
        next.persist(&file, &loaded, false).unwrap();
        assert!(Config::read(&file).mcp_enabled);
        assert!(
            fs::read_to_string(&file)
                .unwrap()
                .contains("mcp_enabled=on")
        );

        let mut back_off = next.clone();
        back_off.mcp_enabled = false;
        back_off.persist(&file, &next, false).unwrap();
        assert!(!Config::read(&file).mcp_enabled);
        assert!(
            fs::read_to_string(&file)
                .unwrap()
                .contains("mcp_enabled=off")
        );
    }

    #[test]
    fn history_defaults_and_limits() {
        let c = Config::parse("history=off\nhistory_max_items=23\nhistory_max_mb=42");
        assert!(!c.history);
        assert_eq!((c.limits.items, c.limits.bytes), (23, 42 << 20));
        let invalid = Config::parse("history=bad\nhistory_max_items=0\nhistory_max_mb=-3");
        assert!(invalid.history_error && !invalid.history && !invalid.retention);
        for mb in [1_u64 << 44, u64::MAX] {
            let huge = Config::parse(&format!("history_max_mb={mb}"));
            assert!(huge.retention);
            assert_eq!(huge.limits.bytes, u64::MAX);
        }
        let large = Config::parse(
            "history=off\nhistory_max_items=5000000000\nhotkey=bad\nunknown\nedge=Left\nhistory_max_mb=99999999",
        );
        assert!(!large.history && large.retention);
        assert_eq!(large.anchor.edge, Edge::Left);
        assert_eq!(
            (large.limits.items, large.limits.bytes),
            (5_000_000_000, 99999999 << 20)
        );
        let bad = Config::parse("history_max_items=oops\nhistory_max_mb=9876");
        assert!(!bad.retention && bad.history);
        assert_eq!(bad.limits.bytes, 9876 << 20);
    }
    #[test]
    fn missing_config_defaults_but_unreadable_disables_history() {
        let d = crate::history::files::Temp::new();
        let p = d.0.join("test.txt");
        assert_eq!(Config::read(&p), Config::default());
        fs::write(&p, [255]).unwrap();
        let c = Config::read(&p);
        assert!(c.history_error && !c.retention && !c.history);
        assert!(c.write(&p).is_err());
        assert_eq!(fs::read(p).unwrap(), [255]);
    }
    #[test]
    fn damaged_config_is_preserved_and_drag_merges_fresh_settings() {
        let d = crate::history::files::Temp::new();
        let p = d.0.join("config.txt");
        let mut c = Config::read(&p);
        for text in ["", "   ", "history=on\0"] {
            fs::write(&p, text).unwrap();
            let bad = Config::read(&p);
            assert!(bad.history_error && !bad.history && !bad.retention);
            assert!(c.write(&p).is_err());
            assert_eq!(fs::read_to_string(&p).unwrap(), text);
        }
        c.anchor.edge = Edge::Left;
        let edits = "\u{feff}# local\r\nedge=Top\r\nfuture=1\r\nhistory=off\r\nposition=34\r\ndisplay=old\r\nsound=off";
        fs::write(&p, edits).unwrap();
        c.write(&p).unwrap();
        assert_eq!(
            fs::read_to_string(&p).unwrap(),
            edits
                .replace("Top", "Left")
                .replace("34", "5000")
                .replace("old", "")
        );
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
    }
    #[test]
    fn drag_recreates_all_settings_and_preserves_safety() {
        let d = crate::history::files::Temp::new();
        let file = d.0.join("config.txt");
        for policy in ["history=off", "history=bad", "history_max_mb=bad"] {
            let c = Config::parse(&format!(
                "{policy}\nwidget=off\nwidget_editor=on\ntray=off\ntray_click=scroll\nhotkeys=off\nscroll_hotkey=Ctrl+A\neditor_hotkey=F2\nafter_copy_path=on\nafter_file=on\nafter_editor=on\nsave_format=jpg\nsave_folder=C:\\example"
            ));
            c.write(&file).unwrap();
            assert_eq!(c, Config::read(&file));
            fs::remove_file(&file).unwrap();
        }
    }
    #[test]
    fn sound_choices_and_volume_are_independent() {
        for value in ["pop", "tick", "blip", "glass", "off"] {
            let config = Config::parse(&format!("sound={value}\nsound_volume=0"));
            assert_eq!(config.sound.name(), value);
            assert_eq!(config.sound_volume, 0);
        }
        for bad in ["-1", "101", "bad"] {
            let c = Config::parse(&format!("sound=invalid\nsound_volume={bad}"));
            assert_eq!(c.sound, Sound::Pop);
            assert_eq!(c.sound_volume, 60);
        }
        assert_eq!(Config::parse("sound_volume=100").sound_volume, 100);
    }
    #[test]
    fn optional_sizes_use_independent_defaults_and_limits() {
        assert_eq!(Config::parse("edge=Top").size, TabSize::default());
        let c = Config::parse("edge=Right\ntab_width=151\ndepth=bad");
        assert_eq!(c.anchor.edge, Edge::Right);
        assert_eq!(
            c.size,
            TabSize {
                width: 151,
                depth: 26
            }
        );
        assert_eq!(
            Config::parse("tab_width=1\ndepth=999").size,
            TabSize {
                width: 96,
                depth: 64
            }
        );
    }
    #[test]
    fn colors_accept_six_hex_digits_and_reject_invalid_values_individually() {
        assert_eq!(hex(Colors::default().region), "#5cbcde");
        assert_eq!(hex(Colors::default().scroll), "#78ac19");
        assert_eq!(hex(Colors::default().scroll_symbol), "#0f2238");
        let c = Config::parse(
            "body_color=#112233\nregion_color=#abcdef\nscroll_color=#F5A623\nscroll_symbol_color=#102030",
        );
        assert_eq!(hex(c.colors.scroll), "#f5a623");
        assert_eq!(hex(c.colors.scroll_symbol), "#102030");
        assert_eq!(hex(c.colors.body), "#112233");
        assert_eq!(hex(c.colors.region), "#abcdef");
        for bad in [
            "#fff",
            "123456",
            "#-00000",
            "#00q123",
            "#12345678",
            "#0\u{e9}001",
        ] {
            assert!(color(bad).is_none());
            let c = Config::parse(&format!("edge=Left\nscroll_color={bad}"));
            assert_eq!(c.colors.scroll, Colors::default().scroll);
            assert_eq!(c.anchor.edge, Edge::Left);
        }
    }

    #[test]
    fn color_migration_runs_once_and_preserves_custom_and_reselected_old_colors() {
        let tmp = crate::history::files::Temp::new();
        let file = tmp.0.join("old-defaults.txt");
        fs::write(
            &file,
            "# old 0.10.2 config\nedge=Top\nposition=5000\ndisplay=\ntab_width=150\ndepth=26\nbody_color=#0f2238\nregion_color=#2f6fe4\nscroll_color=#0fa3a3\nscroll_symbol_color=#ffffff\n",
        )
        .unwrap();
        let migrated = Config::read(&file);
        assert_eq!(migrated.colors, Colors::default());
        assert!(migrated.widget_strip);
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("widget_palette=2"));
        assert!(text.contains("region_color=#5cbcde"));
        assert!(text.contains("scroll_color=#78ac19"));
        assert!(text.contains("scroll_symbol_color=#0f2238"));

        // User later selects the old region and scroll colors again; they stay after reload.
        let mut custom = migrated.clone();
        custom.colors.region = OLD_REGION;
        custom.colors.scroll = OLD_SCROLL;
        custom.colors.scroll_symbol = OLD_SCROLL_SYMBOL;
        custom.persist(&file, &migrated, false).unwrap();
        let reloaded = Config::read(&file);
        assert_eq!(reloaded.colors.region, OLD_REGION);
        assert_eq!(reloaded.colors.scroll, OLD_SCROLL);
        assert_eq!(reloaded.colors.scroll_symbol, OLD_SCROLL_SYMBOL);

        // User-selected custom color stays while old default on another field migrates.
        let partial = tmp.0.join("partial.txt");
        fs::write(
            &partial,
            "region_color=#ff4455\nscroll_color=#0fa3a3\nscroll_symbol_color=#ffffff\n",
        )
        .unwrap();
        let p = Config::read(&partial);
        assert_eq!(p.colors.region, [0xff, 0x44, 0x55]);
        assert_eq!(p.colors.scroll, Colors::default().scroll);
        assert_eq!(p.colors.scroll_symbol, Colors::default().scroll_symbol);
        assert!(
            fs::read_to_string(&partial)
                .unwrap()
                .contains("widget_palette=2")
        );
    }

    #[test]
    fn scroll_symbol_migrates_only_with_scroll_default_and_picks_higher_contrast() {
        // Custom dark scroll color with old white symbol must NOT flip symbol to dark.
        let custom_dark =
            "region_color=#2f6fe4\nscroll_color=#102040\nscroll_symbol_color=#ffffff\n";
        let c = Config::parse(custom_dark);
        assert_eq!(c.colors.region, Colors::default().region);
        assert_eq!(c.colors.scroll, [0x10, 0x20, 0x40]);
        assert_eq!(c.colors.scroll_symbol, [0xff, 0xff, 0xff]);

        // Contrast helper picks white on dark backgrounds and #0f2238 on light/bright backgrounds.
        assert_eq!(contrast_symbol([0x10, 0x20, 0x40]), [0xff, 0xff, 0xff]);
        assert_eq!(contrast_symbol([0x00, 0x00, 0x00]), [0xff, 0xff, 0xff]);
        assert_eq!(contrast_symbol([0x78, 0xac, 0x19]), [0x0f, 0x22, 0x38]);
        assert_eq!(contrast_symbol([0xff, 0xe0, 0x40]), [0x0f, 0x22, 0x38]);
    }

    #[test]
    fn old_config_files_load_cleanly() {
        let old = "\u{feff}edge=Bottom\r\nposition=2500\r\ndisplay=\\\\.\\DISPLAY1\r\nwidget=on\r\nwidget_region=on\r\nwidget_scroll=on\r\nwidget_editor=off\r\nhotkeys=on\r\nhotkey=Alt+Shift+1\r\nscroll_hotkey=\r\neditor_hotkey=\r\nupdates=on\r\ntray=on\r\ntaskbar_click=editor\r\ntray_click=editor\r\nafter_editor=off\r\nafter_file=off\r\nsave_folder=\r\nsave_format=png\r\ntab_width=120\r\ndepth=21\r\nbody_color=#0f2238\r\nregion_color=#2f6fe4\r\nscroll_color=#0fa3a3\r\nscroll_symbol_color=#ffffff\r\nsound=pop\r\nsound_volume=60\r\nhistory=on\r\nhistory_max_items=1000\r\nhistory_max_mb=2048\r\n";
        let c = Config::parse(old);
        assert_eq!(c.anchor.edge, Edge::Bottom);
        assert_eq!(c.anchor.position, 2500);
        assert_eq!(
            c.size,
            TabSize {
                width: 120,
                depth: 21
            }
        );
        assert!(c.widget_strip);
        assert_eq!(c.colors, Colors::default());
        assert!(c.history && c.retention && !c.history_error);
    }
    #[test]
    fn damaged_settings_reset_to_defaults() {
        for text in [
            "edge=up",
            "position=10001",
            "hotkey=Shift+Shift+X",
            "hotkey=F25",
            "hotkey=A",
            "oops",
        ] {
            assert_eq!(Config::parse(text), Config::default());
        }
        let c = Config::parse("# example\nedge=left\nposition=0\ndisplay=side\nhotkey=Ctrl+F10");
        assert_eq!(
            c.anchor,
            Anchor {
                display: "side".into(),
                edge: Edge::Left,
                position: 0
            }
        );
        assert_eq!(
            shortcut(&c.hotkey),
            Some((MOD_CONTROL | MOD_NOREPEAT, u32::from(VK_F10.0)))
        );
        assert_eq!(
            shortcut(&Config::default().hotkey),
            Some((MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 49))
        );
    }

    #[test]
    fn history_search_defaults_on_and_persists_off() {
        assert!(Config::default().history_search);
        assert!(Config::parse("history=on").history_search);
        assert!(!Config::parse("history_search=off").history_search);
        assert!(Config::parse("history_search=on").history_search);
        // Invalid value falls back to default (on).
        assert!(Config::parse("history_search=maybe").history_search);

        let tmp = crate::history::files::Temp::new();
        let file = tmp.0.join("config.txt");
        let old = Config::default();
        let mut off = old.clone();
        off.history_search = false;
        off.persist(&file, &old, false).unwrap();
        assert!(!Config::read(&file).history_search);
    }
}

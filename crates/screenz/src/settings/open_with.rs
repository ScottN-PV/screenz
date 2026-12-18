use super::*;
pub fn draw(p: &mut Page, c: &Config, status: Status, icons: [bool; 3]) {
    p.y = 72;
    p.subtitle = "Select each way to start a capture or open the editor.";
    p.row(
        "Widget",
        "Always on top. The fastest with the mouse.\nDouble-click the two lines to open the editor.",
        70,
        Some((Widget, c.widget)),
    );
    p.choices(&[
        (Zone(0), "Region", 69, c.zones[0]),
        (Zone(1), "Scrolling", 76, c.zones[1]),
    ]);
    p.row(
        "Hotkeys",
        "Click a field, then press the keys.",
        80,
        Some((Keys, c.hotkeys)),
    );
    for (i, key) in c.keys().iter().enumerate() {
        let (x, y, w) = [(451, -17, 149), (606, -17, 158), (606, 17, 158)][i];
        p.field(
            Record(i),
            &format!(
                "{}   {}",
                ["Region", "Scrolling", "Editor"][i],
                if key.is_empty() { "Not set" } else { key }
            ),
            x,
            y,
            w,
        )
    }
    p.row(
        "System tray icon",
        "A click does the selected action.\nRight-click shows all.",
        66,
        Some((Tray, c.tray)),
    );
    p.choices(&[
        (Click(0), "Region", 69, c.tray_click == 0),
        (Click(1), "Scrolling", 76, c.tray_click == 1),
        (Click(2), "Editor", 62, c.tray_click == 2),
    ]);
    p.row(
        "Taskbar icon",
        "Find Screenz in Start, right-click, then\nselect Pin to taskbar.",
        68,
        None,
    );
    p.choices(&[
        (Pinned(0), "Region", 69, c.pinned == 0),
        (Pinned(1), "Scrolling", 76, c.pinned == 1),
        (Pinned(2), "Editor", 62, c.pinned == 2),
    ]);
    p.row("Desktop icons", "", 50, None);
    p.choices(&[
        (Desktop(0), "Region", 69, icons[0]),
        (Desktop(1), "Scrolling", 76, icons[1]),
        (Desktop(2), "Editor", 62, icons[2]),
    ]);
    p.row(
        "Start with Windows",
        match status {
            Status::Disabled => "Disabled in Task Manager",
            Status::Unavailable => "Startup status unavailable",
            _ => "Screenz is ready after you sign in.",
        },
        52,
        Some((Startup, status == Status::On)),
    );
    p.note = "With the widget and tray off, run screenz.exe to open Settings.".into();
}

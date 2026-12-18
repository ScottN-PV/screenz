use super::*;
pub fn draw(p: &mut Page) {
    p.y = 72;
    p.subtitle = concat!(
        "Quick reference for Screenz ",
        env!("CARGO_PKG_VERSION"),
        "."
    );
    p.row(
        "Region capture",
        "Point at the edge strip and click the blue icon, or press your hotkey.\nDrag a box to copy it to the clipboard. Press Esc to cancel.",
        62,
        None,
    );
    p.row(
        "Scrolling capture",
        "Click the green icon and drag around a scrollable area.\nUse Auto to scroll for you, or scroll by hand. Click Done when finished.",
        62,
        None,
    );
    p.row(
        "Editor, Settings, and color picker",
        "Double-click the two lines for History, click the gear, or right-click the widget.\nIn the editor, click Pick a color to sample any pixel. Press Space to hide the editor.",
        64,
        None,
    );
    p.row(
        "Command line",
        "Run screenz-cli.exe (path in Settings > Capture) without a running app.\nCommands: capture (--window, --hwnd, --active, --region, --monitor), last, list.",
        64,
        None,
    );
    p.row(
        "Updates",
        "Screenz checks GitHub for signed releases and shows a dot when one is ready.\nClick Update on the widget or in Settings > Updates to install.",
        62,
        None,
    );
    p.row(
        "Known limits",
        "DRM video captures black. Elevated windows cannot be auto-scrolled.\nScrolling capture stops at 60,000 px height, or earlier for wide areas.",
        64,
        None,
    );
}

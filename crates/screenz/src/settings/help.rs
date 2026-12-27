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
        "History, editor, and color picker",
        "Double-click the widget for History. While picking a color, press Space to hide the editor.\nUse Copy image (Ctrl+C) or Copy path (Ctrl+Shift+C); file path mode pastes files in Explorer.",
        64,
        None,
    );
    p.row(
        "Command line & AI agents",
        "Run screenz-cli.exe (Settings > Capture): capture, crop, pages, last, list, mcp.\nTurn on the local MCP server in Settings > AI agents before connecting an AI client.",
        64,
        None,
    );
    p.row(
        "Sharing & updates",
        "Captures stay on your computer unless you share them (optional S3 / R2 in Settings > Sharing).\nSigned updates from GitHub show an amber dot; click Update to install.",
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

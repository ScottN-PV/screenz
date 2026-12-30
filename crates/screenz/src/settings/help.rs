use super::*;
pub fn draw(p: &mut Page) {
    p.y = 68;
    p.subtitle = concat!(
        "Quick reference for Screenz ",
        env!("CARGO_PKG_VERSION"),
        "."
    );
    p.row(
        "Region capture",
        "Click the blue icon on the edge strip or press your hotkey; drag to copy, Esc to cancel.",
        42,
        None,
    );
    p.row(
        "Scrolling capture",
        "Click the green icon, drag a scrollable area, use Auto or scroll by hand, then click Done.",
        42,
        None,
    );
    p.row(
        "History, editor, and color picker",
        "Double-click the widget for History. While picking a color, press Space to hide the editor.\nUse Copy image (Ctrl+C) or Copy path (Ctrl+Shift+C); file path mode pastes files in Explorer.",
        58,
        None,
    );
    p.row(
        "Command line & AI agents",
        "Run screenz-cli.exe (Settings > Capture): capture, crop, pages, last, list, mcp.\nTurn on the local MCP server in Settings > AI agents before connecting an AI client.",
        58,
        None,
    );
    p.row(
        "Sharing & updates",
        "Captures stay on your computer unless you share them (optional S3 / R2 in Settings > Sharing).\nSigned updates from GitHub show an amber dot; click Update to install.",
        58,
        None,
    );
    p.row(
        "Known limits",
        "DRM captures black; elevated windows cannot auto-scroll; scroll stops at 60,000 px (less if wide).",
        42,
        None,
    );
    p.row(
        "Help and problem reports",
        "Questions and ideas go to Discussions. Report a bug that you can reproduce with the bug form.\nOne person reads reports, often once a week. The form opens in your browser\nwith your Screenz version, Windows version, and display setup filled in.",
        86,
        None,
    );
    p.header_buttons(&[
        (OpenHelpPage, "Open help page", 124),
        (ReportBug, "Report a bug", 106),
    ]);
}

use super::*;
pub fn draw(p: &mut Page) {
    p.y = 72;
    p.subtitle = concat!(
        "Screenz ",
        env!("CARGO_PKG_VERSION"),
        "    ·    Build ",
        env!("SCREENZ_COMMIT")
    );
    p.row(
        "Welcome page",
        "Quick guide to the widget, actions, and hotkeys.",
        52,
        None,
    );
    p.button(ShowWelcome, "Show welcome page", 154);
    p.row(
        "License",
        "Screenz is free software under the GNU General Public License,\nversion 3 or later.",
        74,
        None,
    );
    p.choices(&[
        (OpenLicense, "Read license", 96, false),
        (SourceCode, "Source code", 98, false),
    ]);
    p.row(
        "Privacy",
        "Captures stay on your computer unless you share them. Screenz sends no telemetry.\nUpdate checks read GitHub and download a new setup when a newer version exists.\nScreenz installs the update only when you click Update.",
        84,
        None,
    );
    p.row(
        "Report a problem",
        "Opens the log folder. Logs contain no images.",
        54,
        None,
    );
    p.button(Logs, "Open logs", 91);
    p.row("Restore default settings", "Keeps your captures.", 54, None);
    p.button(Restore, "Restore", 84);
    p.row(
        "Third-party licenses",
        "Open-source licenses for bundled components.",
        54,
        None,
    );
    p.button(Licenses, "Open file", 91);
}

use super::*;
pub fn draw(p: &mut Page) {
    p.subtitle = concat!(
        "Screenz ",
        env!("CARGO_PKG_VERSION"),
        "    ·    Build ",
        env!("SCREENZ_COMMIT")
    );
    p.row(
        "Welcome page",
        "Quick guide to the widget, actions, and hotkeys.",
        64,
        None,
    );
    p.button(ShowWelcome, "Show welcome page", 164);
    p.row(
        "Privacy",
        "Captures stay on this computer. Screenz sends no capture and no personal data.\nUpdate checks read GitHub and download a new setup when a newer version exists.\nScreenz installs the update only when you click Update.",
        98,
        None,
    );
    p.row(
        "Report a problem",
        "Opens the log folder. Logs contain no images.",
        64,
        None,
    );
    p.button(Logs, "Open logs", 91);
    p.row("Restore default settings", "Keeps your captures.", 64, None);
    p.button(Restore, "Restore", 84);
    p.row(
        "Third-party licenses",
        "Open-source licenses for bundled components.",
        64,
        None,
    );
    p.button(Licenses, "Open file", 91);
}

use super::*;
pub fn draw(p: &mut Page, policy: &crate::policy::Policy) {
    p.y = 72;
    p.subtitle = concat!(
        "Screenz ",
        env!("CARGO_PKG_VERSION"),
        "    ·    Build ",
        env!("SCREENZ_COMMIT")
    );
    let managed = policy.any();
    if managed {
        p.row(
            "Organization policy",
            crate::policy::ABOUT_MANAGED_MESSAGE,
            46,
            None,
        );
    }
    p.row(
        "Welcome page",
        "Quick guide to the widget, actions, and hotkeys.",
        if managed { 46 } else { 52 },
        None,
    );
    p.button(ShowWelcome, "Show welcome page", 154);
    p.row(
        "License",
        "Screenz is free software under the GNU General Public License,\nversion 3 or later.",
        if managed { 62 } else { 74 },
        None,
    );
    p.choices(&[
        (OpenLicense, "Read license", 96, false),
        (SourceCode, "Source code", 98, false),
    ]);
    p.row(
        "Privacy",
        "Captures stay on your computer unless you share them or connect an AI agent.\nScreenz sends no telemetry. Update checks read GitHub and download a newer setup.\nScreenz installs the update only when you click Update.",
        if managed { 76 } else { 84 },
        None,
    );
    p.row(
        "Report a problem",
        "Opens the log folder. Logs contain no images.",
        if managed { 46 } else { 54 },
        None,
    );
    p.button(Logs, "Open logs", 91);
    p.row(
        "Restore default settings",
        "Keeps your captures.",
        if managed { 46 } else { 54 },
        None,
    );
    p.button(Restore, "Restore", 84);
    p.row(
        "Third-party licenses",
        "Open-source licenses for bundled components.",
        if managed { 46 } else { 54 },
        None,
    );
    p.button(Licenses, "Open file", 91);
}

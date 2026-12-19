use super::*;
pub fn draw(p: &mut Page, c: &Config) {
    p.subtitle = "What happens after each capture.";
    p.row(
        "Copy to the clipboard",
        "Always on. This is the main job of Screenz.",
        62,
        None,
    );
    p.row(
        "Also copy the file path as text",
        "Copies the History file path with the picture (needs History on).\nImage apps paste the picture; text editors paste the file path.",
        80,
        Some((CopyPath, c.after.copy_path)),
    );
    p.row(
        "Open the editor after a capture",
        "",
        62,
        Some((Editor, c.after.editor)),
    );
    let path = if c.after.folder.as_os_str().is_empty() {
        r"Pictures\Screenz".into()
    } else {
        c.after.folder.display().to_string()
    };
    p.row(
        "Also save a file",
        &format!("Folder: {path}"),
        76,
        Some((File, c.after.file)),
    );
    p.choices(&[
        (Folder, "Folder…", 78, false),
        (Format(false), "PNG", 54, !c.after.jpg),
        (Format(true), "JPG", 54, c.after.jpg),
    ]);
    let cli = window::cli_display_path();
    p.row("Command line", &cli, 72, None);
    p.button(CopyCliPath, "Copy path", 96);
    if !c.history {
        if c.after.editor && c.after.copy_path {
            p.note =
                "History is off. File path copy is paused, and use Save as in the editor.".into();
        } else if c.after.editor {
            p.note = "History is off. Use Save as before you close the editor.".into();
        } else if c.after.copy_path {
            p.note =
                "History is off. Turn on History in Settings > History to copy file paths.".into();
        }
    }
}

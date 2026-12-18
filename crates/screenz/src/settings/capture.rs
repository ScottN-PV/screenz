use super::*;
pub fn draw(p: &mut Page, c: &Config) {
    p.subtitle = "What happens after each capture.";
    p.row(
        "Copy to the clipboard",
        "Always on. This is the main job of Screenz.",
        74,
        None,
    );
    p.row(
        "Open the editor after a capture",
        "",
        72,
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
        82,
        Some((File, c.after.file)),
    );
    p.choices(&[
        (Folder, "Folder…", 78, false),
        (Format(false), "PNG", 54, !c.after.jpg),
        (Format(true), "JPG", 54, c.after.jpg),
    ]);
    if c.after.editor && !c.history {
        p.note = "History is off. Use Save as before you close the editor.".into()
    }
}

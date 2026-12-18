use std::process::Command;
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("rev-parse")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}
#[path = "src/tray/pixel.rs"]
mod pixel;
#[path = "resources.rs"]
mod resources;
fn main() {
    let commit = git(&["--verify", "HEAD"]).unwrap_or_else(|| "unknown".into());
    resources::compile(&commit);
    println!("cargo:rerun-if-changed=build.rs");
    if let Some(dir) = git(&["--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
    }
    if let Some(dir) = git(&["--git-common-dir"])
        && let Ok(branch) = Command::new("git").args(["symbolic-ref", "HEAD"]).output()
        && branch.status.success()
    {
        println!(
            "cargo:rerun-if-changed={dir}/{}",
            String::from_utf8_lossy(&branch.stdout).trim()
        );
    }
    println!(
        "cargo:rustc-env=SCREENZ_COMMIT={}",
        git(&["--short=7", "HEAD"]).unwrap_or_else(|| "unknown".into())
    );
}

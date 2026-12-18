use std::{env, fs, path::PathBuf, process::Command};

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

fn compile_resources(commit: &str) {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let name = if env::var_os("CARGO_FEATURE_SETUP_TEST").is_some() {
        "Screenz Test"
    } else {
        "Screenz"
    };
    let ver = env!("CARGO_PKG_VERSION");
    let nums = ver.replace('.', ",");
    let rc = format!(
        r#"1 VERSIONINFO
FILEVERSION {nums},0
PRODUCTVERSION {nums},0
FILEOS 0x40004
FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "Comments", "Commit {commit}\0"
   VALUE "CompanyName", "Screenz\0"
   VALUE "FileDescription", "{name} command line\0"
   VALUE "FileVersion", "{ver}\0"
   VALUE "ProductName", "{name}\0"
   VALUE "ProductVersion", "{ver}\0"
   VALUE "OriginalFilename", "screenz-cli.exe\0"
   VALUE "InternalName", "screenz-cli\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END"#
    );
    fs::write(out.join("screenz-cli.rc"), rc).unwrap();
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap()).join(r"Windows Kits\10\bin");
    let compiler = fs::read_dir(sdk)
        .into_iter()
        .flatten()
        .flatten()
        .map(|d| d.path().join("x64/rc.exe"))
        .filter(|p| p.is_file())
        .max()
        .unwrap_or_else(|| "rc.exe".into());
    assert!(
        Command::new(compiler)
            .current_dir(&out)
            .args(["/nologo", "screenz-cli.rc"])
            .status()
            .expect("Windows SDK resource compiler")
            .success()
    );
    println!(
        "cargo:rustc-link-arg-bin=screenz-cli={}",
        out.join("screenz-cli.res").display()
    );
}

fn main() {
    let commit = git(&["--verify", "HEAD"]).unwrap_or_else(|| "unknown".into());
    compile_resources(&commit);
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

use std::{env, fs, path::PathBuf, process::Command};

fn icon() -> Vec<u8> {
    let sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];
    let mut data = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = Vec::new();
    for n in sizes {
        let start = images.len();
        let mask = (n + 31) / 32 * 4;
        for v in [40i32, n, n * 2, 0x200001, 0, n * n * 4, 0, 0, 0, 0] {
            images.extend(v.to_le_bytes());
        }
        let mut and = vec![0; (mask * n) as usize];
        for y in 0..n {
            for x in 0..n {
                let p = crate::pixel::pixel(n, x, n - y - 1);
                images.extend(p.to_le_bytes());
                if p == 0 {
                    and[(y * mask + x / 8) as usize] |= 128 >> (x % 8);
                }
            }
        }
        images.extend(and);
        data.extend([n as u8, n as u8, 0, 0, 1, 0, 32, 0]);
        data.extend(((images.len() - start) as u32).to_le_bytes());
        data.extend(((6 + 16 * sizes.len() + start) as u32).to_le_bytes());
    }
    data.extend(images);
    data
}

pub fn compile(commit: &str) {
    println!("cargo:rerun-if-changed=src/tray/pixel.rs");
    println!("cargo:rerun-if-changed=resources.rs");
    println!("cargo:rerun-if-env-changed=SCREENZ_ICON_OUT");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let bytes = icon();
    fs::write(out.join("screenz.ico"), &bytes).unwrap();
    if let Some(path) = env::var_os("SCREENZ_ICON_OUT") {
        fs::write(path, bytes).unwrap();
    }
    let name = if env::var_os("CARGO_FEATURE_SETUP_TEST").is_some() {
        "Screenz Test"
    } else {
        "Screenz"
    };
    let ver = env!("CARGO_PKG_VERSION");
    let nums = ver.replace('.', ",");
    let rc = format!(
        r#"1 ICON "screenz.ico"
1 VERSIONINFO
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
   VALUE "FileDescription", "{name} - Screen capture and editor\0"
   VALUE "FileVersion", "{ver}\0"
   VALUE "ProductName", "{name}\0"
   VALUE "ProductVersion", "{ver}\0"
   VALUE "OriginalFilename", "screenz.exe\0"
   VALUE "InternalName", "{name}\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END"#
    );
    fs::write(out.join("screenz.rc"), rc).unwrap();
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
            .args(["/nologo", "screenz.rc"])
            .status()
            .expect("Windows SDK resource compiler")
            .success()
    );
    println!(
        "cargo:rustc-link-arg-bin=screenz={}",
        out.join("screenz.res").display()
    );
}

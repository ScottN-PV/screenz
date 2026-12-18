use crate::{Result, history::codec::Apartment, identity, tray::Command};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::PROPERTYKEY,
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, MoveFileW},
        System::Com::{StructuredStorage::PROPVARIANT, *},
        UI::Shell::{
            Common::{IObjectArray, IObjectCollection},
            PropertiesSystem::IPropertyStore,
            *,
        },
    },
    core::{GUID, HSTRING, Interface},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum Launch {
    Default = 1,
    Region,
    Scroll,
    Editor,
    Settings,
    Pinned,
    Background,
    Installed,
}
impl Launch {
    const ALL: [Self; 8] = [
        Self::Default,
        Self::Region,
        Self::Scroll,
        Self::Editor,
        Self::Settings,
        Self::Pinned,
        Self::Background,
        Self::Installed,
    ];
    pub fn decode(code: usize) -> Option<Self> {
        Self::ALL.get(code.checked_sub(1)?).copied()
    }
    pub fn parse(arg: Option<&str>) -> Option<Self> {
        match arg {
            None => Some(Self::Default),
            Some("--pinned") => Some(Self::Pinned),
            Some("--after-setup") => Some(Self::Installed),
            Some("--background") => Some(Self::Background),
            Some(s) => TASKS
                .iter()
                .position(|(_, a)| s == *a)
                .map(|i| Self::ALL[i + 1]),
        }
    }
    pub fn command(self, pinned: usize, hidden: bool) -> Option<Command> {
        Some(match self {
            Self::Default if hidden => Command::Settings,
            Self::Default | Self::Editor => Command::History,
            Self::Region => Command::Region,
            Self::Scroll => Command::Scroll,
            Self::Settings => Command::Settings,
            Self::Pinned => [Command::Region, Command::Scroll, Command::History][pinned],
            Self::Background | Self::Installed => return None,
        })
    }
}
const TASKS: [(&str, &str); 4] = [
    ("Capture region", "--region"),
    ("Capture scrolling area", "--scroll"),
    ("History", "--editor"),
    ("Settings", "--settings"),
];
const APP_KEY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
const TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};
fn property() -> PROPVARIANT {
    PROPVARIANT::from(unsafe { identity::APP.to_string().unwrap() }.as_str())
}
fn link(i: usize) -> Result<IShellLinkW> {
    let exe = std::env::current_exe()?;
    let path = HSTRING::from(exe.as_os_str());
    let (title, args) = TASKS[i];
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&path)?;
        l.SetArguments(&HSTRING::from(args))?;
        l.SetDescription(&HSTRING::from(format!("{} - {title}", identity::NAME)))?;
        l.SetIconLocation(&path, 0)?;
        let store: IPropertyStore = l.cast()?;
        store.SetValue(&APP_KEY, &property())?;
        store.SetValue(&TITLE, &PROPVARIANT::from(title))?;
        store.Commit()?;
        Ok(l)
    }
}
pub fn jump_list() -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.SetAppID(identity::APP)?;
        let _: IObjectArray = list.BeginList(&mut 0)?;
        let tasks: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        for i in 0..TASKS.len() {
            tasks.AddObject(&link(i)?)?;
        }
        list.AddUserTasks(&tasks.cast::<IObjectArray>()?)?;
        list.CommitList()?;
    }
    Ok(())
}
fn desktop() -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        use std::os::windows::ffi::OsStringExt;
        let path = std::ffi::OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0.cast()));
        Ok(path.into())
    }
}
fn path(base: &Path, i: usize) -> PathBuf {
    base.join(format!(
        "{}{}.lnk",
        identity::NAME,
        [" - Region", " - Scrolling", ""][i]
    ))
}
fn owned(path: &Path, i: usize) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(false);
    }
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.cast::<IPersistFile>()?
            .Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
        let mut arg = [0; 256];
        let mut desc = [0; 256];
        let mut dest = [0; 32768];
        l.GetArguments(&mut arg)?;
        l.GetDescription(&mut desc)?;
        l.GetPath(&mut dest, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        let text =
            |b: &[u16]| String::from_utf16_lossy(b.split(|v| *v == 0).next().unwrap_or_default());
        Ok(text(&arg) == TASKS[i].1
            && text(&desc) == format!("{} - {}", identity::NAME, TASKS[i].0)
            && text(&dest).eq_ignore_ascii_case(&std::env::current_exe()?.to_string_lossy())
            && l.cast::<IPropertyStore>()?.GetValue(&APP_KEY)? == property())
    }
}
fn set(base: &Path, i: usize, on: bool) -> Result<()> {
    let dest = path(base, i);
    let ours = match owned(&dest, i) {
        Ok(ours) => ours,
        Err(_) if on && dest.try_exists()? => return Err("Another shortcut has this name.".into()),
        Err(e) => return Err(e),
    };
    if on == ours {
        return Ok(());
    }
    if !on {
        fs::remove_file(dest)?;
        return Ok(());
    }
    if dest.try_exists()? {
        return Err("Another shortcut has this name.".into());
    }
    let tmp = base.join(format!(
        ".{}-{}-{}",
        identity::NAME,
        std::process::id(),
        crate::history::files::utc_now()
    ));
    fs::create_dir(&tmp)?;
    let file = tmp.join("shortcut.lnk");
    let save = (|| -> Result<()> {
        unsafe {
            link(i)?
                .cast::<IPersistFile>()?
                .Save(&HSTRING::from(file.as_os_str()), true)?;
            MoveFileW(
                &HSTRING::from(file.as_os_str()),
                &HSTRING::from(dest.as_os_str()),
            )?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(file);
    let _ = fs::remove_dir(tmp);
    save
}
pub fn icons() -> [bool; 3] {
    desktop()
        .map(|dir| std::array::from_fn(|i| owned(&path(&dir, i), i).unwrap_or(false)))
        .unwrap_or_default()
}
pub fn shortcut(i: usize, on: bool) -> Result<()> {
    set(&desktop()?, i, on)
}
pub fn desktop_editor() -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    shortcut(2, true)
}
pub fn uninstall_options() -> Result<()> {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    if unsafe {
        MessageBoxW(
            None,
            w!(
                "Permanently delete all Screenz history, edits and settings for this account? Select No to keep them. Separately exported files stay in their folders."
            ),
            identity::TITLE,
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        )
    } != IDYES
    {
        return Ok(());
    }
    use crate::history::{Limits, directory, files::Folder};
    let path = directory()?;
    if path.exists() {
        let folder = Folder::open(&path)?;
        folder.clean_parts()?;
        folder.retain(Limits { items: 0, bytes: 0 }, &std::sync::Mutex::new(None))?;
        folder.clear_limits_on_uninstall()?;
        drop(folder);
        let _ = fs::remove_dir(path);
    }
    for (var, files) in [
        ("APPDATA", &["config.txt"][..]),
        (
            "LOCALAPPDATA",
            &[
                "history-window.txt",
                "trace.csv",
                "scroll.csv",
                "screenz.log",
                "screenz.state",
            ][..],
        ),
    ] {
        let dir =
            PathBuf::from(std::env::var_os(var).ok_or("no user profile")?).join(identity::NAME);
        if !dir.exists() {
            continue;
        }
        let guard = Folder::open(&dir)?;
        for file in files {
            let name = dir.join(file);
            if let Ok(meta) = name.symlink_metadata()
                && meta.is_file()
                && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
            {
                fs::remove_file(name)?;
            }
        }
        drop(guard);
        let _ = fs::remove_dir(dir);
    }
    Ok(())
}

pub fn cleanup() -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    for i in 0..3 {
        if icons()[i] {
            shortcut(i, false)?;
        }
    }
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        if let Err(e) = list.DeleteList(identity::APP) {
            use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
            if e.code() != ERROR_FILE_NOT_FOUND.to_hresult() {
                return Err(e.into());
            }
        }
    }
    if let Err(e) = crate::update::cleanup_on_uninstall() {
        crate::log::record(format!("uninstall updates cleanup: {e}"));
    }
    Ok(())
}
#[test]
fn launch_routes() {
    for a in Launch::ALL {
        assert_eq!(Launch::decode(a as usize), Some(a));
    }
    assert_eq!(Launch::decode(0), None);
    assert_eq!(Launch::decode(9), None);
    assert_eq!(crate::config::Config::default().pinned, 2);
    for slot in 0..3 {
        assert_eq!(
            Launch::parse(None).unwrap().command(slot, false),
            Some(Command::History)
        );
        assert_eq!(
            Launch::parse(None).unwrap().command(slot, true),
            Some(Command::Settings)
        );
        for (arg, action) in [("region", 0), ("scroll", 1), ("editor", 2)] {
            let c = crate::config::Config::parse(&format!("taskbar_click={arg}"));
            assert_eq!(c.pinned, action);
            assert_eq!(
                Launch::Pinned.command(action, true),
                Launch::Pinned.command(action, false)
            );
        }
    }

    assert_eq!(Launch::Installed.command(1, true), None);
    assert_eq!(Launch::Background.command(1, true), None);
    for (i, c) in [
        Command::Region,
        Command::Scroll,
        Command::History,
        Command::Settings,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            Launch::parse(Some(TASKS[i].1)).unwrap().command(2, false),
            Some(c)
        );
        if i < 3 {
            assert_eq!(Launch::Pinned.command(i, false), Some(c));
        }
    }
}
#[test]
fn shortcuts_preserve_foreign_files() -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    for (i, (name, _)) in TASKS.iter().enumerate() {
        let store: IPropertyStore = link(i)?.cast()?;
        unsafe {
            assert!(store.GetValue(&APP_KEY)? == property());
            assert!(store.GetValue(&TITLE)? == PROPVARIANT::from(*name));
        }
    }
    let tmp = crate::history::files::Temp::new();
    for i in 0..3 {
        let dest = path(&tmp.0, i);
        set(&tmp.0, i, true)?;
        assert!(owned(&dest, i)?);
        set(&tmp.0, i, false)?;
        assert!(!dest.exists());
        fs::write(&dest, b"foreign")?;
        let _ = set(&tmp.0, i, false);
        assert_eq!(
            set(&tmp.0, i, true).unwrap_err().to_string(),
            "Another shortcut has this name."
        );
        assert_eq!(fs::read(dest)?, b"foreign");
    }
    Ok(())
}

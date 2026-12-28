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
fn remove_agent_store(agent_dir: &Path) -> Result<()> {
    if !agent_dir.exists() {
        return Ok(());
    }
    let guard = crate::history::files::Folder::open(agent_dir)?;
    let mut first_err: Result<()> = Ok(());
    for entry in fs::read_dir(agent_dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                if first_err.is_ok() {
                    first_err = Err(e.into());
                }
                continue;
            }
        };
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            continue;
        }
        let is_agent_file = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("png")
                    || ext.eq_ignore_ascii_case("json")
                    || ext.eq_ignore_ascii_case("part")
            });
        if is_agent_file
            && let Err(e) = fs::remove_file(path)
            && first_err.is_ok()
        {
            first_err = Err(e.into());
        }
    }
    drop(guard);
    let _ = fs::remove_dir(agent_dir);
    first_err
}

fn uninstall_data_in(local_dir: &Path, roaming_dir: &Path, delete_all: bool) -> Result<()> {
    if !delete_all {
        return Ok(());
    }
    use crate::history::files::Folder;
    let mut first_err: Result<()> = Ok(());
    let mut record = |res: Result<()>| {
        if let Err(e) = res
            && first_err.is_ok()
        {
            first_err = Err(e);
        }
    };
    let history_dir = local_dir.join("history");
    if history_dir.exists() {
        match Folder::open(&history_dir) {
            Ok(folder) => {
                record(folder.clean_parts());
                record(folder.purge_on_uninstall(&std::sync::Mutex::new(None)));
                record(folder.clear_limits_on_uninstall());
                drop(folder);
                let _ = fs::remove_dir(history_dir);
            }
            Err(e) => record(Err(e)),
        }
    }
    record(remove_agent_store(&local_dir.join("agent")));
    for (dir, files) in [
        (roaming_dir, &["config.txt"][..]),
        (
            local_dir,
            &[
                "history-window.txt",
                "trace.csv",
                "scroll.csv",
                "screenz.log",
                "screenz.state",
                "share-creds.dpapi",
                "share-state.json",
            ][..],
        ),
    ] {
        if !dir.exists() {
            continue;
        }
        let guard = match Folder::open(dir) {
            Ok(g) => g,
            Err(e) => {
                record(Err(e));
                continue;
            }
        };
        for file in files {
            let name = dir.join(file);
            if let Ok(meta) = name.symlink_metadata()
                && meta.is_file()
                && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
            {
                record(fs::remove_file(name).map_err(Into::into));
            }
        }
        if dir == local_dir
            && let Ok(entries) = fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(s) = name.to_str()
                    && ((s.starts_with("share-creds.dpapi.") && s.ends_with(".tmp"))
                        || (s.starts_with("share-state.json.") && s.ends_with(".part")))
                {
                    let p = entry.path();
                    if let Ok(meta) = p.symlink_metadata()
                        && meta.is_file()
                        && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
                    {
                        record(fs::remove_file(p).map_err(Into::into));
                    }
                }
            }
        }
        drop(guard);
        let _ = fs::remove_dir(dir);
    }
    first_err
}

pub fn uninstall_options() -> Result<()> {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    let delete_all = unsafe {
        MessageBoxW(
            None,
            w!(
                "Permanently delete all Screenz history, edits and settings for this account? Select No to keep them. Separately exported files stay in their folders."
            ),
            identity::TITLE,
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        )
    } == IDYES;
    if !delete_all {
        return Ok(());
    }
    let local_dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("no user profile")?)
        .join(identity::NAME);
    let roaming_dir =
        PathBuf::from(std::env::var_os("APPDATA").ok_or("no user profile")?).join(identity::NAME);
    uninstall_data_in(&local_dir, &roaming_dir, true)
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

#[test]
fn uninstall_data_removes_agent_store_on_yes_and_preserves_on_no() -> Result<()> {
    let tmp = crate::history::files::Temp::new();
    let local_dir = tmp.0.join("local").join("Screenz");
    let roaming_dir = tmp.0.join("roaming").join("Screenz");
    let agent_dir = local_dir.join("agent");
    let history_dir = local_dir.join("history");
    fs::create_dir_all(&agent_dir)?;
    fs::create_dir_all(&history_dir)?;
    fs::create_dir_all(&roaming_dir)?;
    let png = agent_dir.join("agent-134116992000000000-100x80.png");
    let sidecar = agent_dir.join("agent-134116992000000000-100x80.json");
    let part = agent_dir.join("agent-134116992000000000-100x80.png.1.0.part");
    let ocr_ver = history_dir.join(crate::history::files::OCR_VERSION_FILE);
    let ocr_ver_part = history_dir.join(format!(
        "{}.1.0.part",
        crate::history::files::OCR_VERSION_FILE
    ));
    let cfg = roaming_dir.join("config.txt");
    fs::write(&png, b"png")?;
    fs::write(&sidecar, b"{}")?;
    fs::write(&part, b"part")?;
    fs::write(&ocr_ver, b"0.16.0")?;
    fs::write(&ocr_ver_part, b"0.16.0")?;
    fs::write(&cfg, b"history=on\n")?;

    // No ("keep data") must preserve agent\, history\ and all their files.
    uninstall_data_in(&local_dir, &roaming_dir, false)?;
    assert!(agent_dir.exists());
    assert!(png.exists() && sidecar.exists() && part.exists() && cfg.exists());
    assert!(ocr_ver.exists() && ocr_ver_part.exists());

    // Yes ("delete all") must remove .png, .json, .part inside agent\, ocr-version.v1 in history\, and delete dirs.
    uninstall_data_in(&local_dir, &roaming_dir, true)?;
    assert!(!png.exists());
    assert!(!sidecar.exists());
    assert!(!part.exists());
    assert!(!ocr_ver.exists());
    assert!(!ocr_ver_part.exists());
    assert!(!agent_dir.exists());
    assert!(!history_dir.exists());
    assert!(!local_dir.exists());
    assert!(!cfg.exists());
    assert!(!roaming_dir.exists());

    // A locked file in agent\ must not abort deletion of remaining agent\ files, config.txt, or logs.
    fs::create_dir_all(&agent_dir)?;
    fs::create_dir_all(&roaming_dir)?;
    let locked_png = agent_dir.join("agent-134116992000000001-100x80.png");
    let other_json = agent_dir.join("agent-134116992000000002-100x80.json");
    let log_file = local_dir.join("screenz.log");
    fs::write(&locked_png, b"locked")?;
    fs::write(&other_json, b"{}")?;
    fs::write(&log_file, b"log")?;
    fs::write(&cfg, b"history=on\n")?;

    use std::os::windows::fs::OpenOptionsExt;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&locked_png)?;
    let res = uninstall_data_in(&local_dir, &roaming_dir, true);
    assert!(res.is_err(), "locked agent file must report an error");
    assert!(
        !other_json.exists(),
        "unlocked agent files must still be removed"
    );
    assert!(!cfg.exists(), "config.txt must still be removed");
    assert!(!log_file.exists(), "screenz.log must still be removed");
    drop(lock);
    Ok(())
}

#[test]
fn uninstall_data_continues_past_locked_history_png() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = crate::history::files::Temp::new();
    let local_dir = tmp.0.join("local").join("Screenz");
    let roaming_dir = tmp.0.join("roaming").join("Screenz");
    let history_dir = local_dir.join("history");
    let agent_dir = local_dir.join("agent");
    fs::create_dir_all(&history_dir)?;
    fs::create_dir_all(&agent_dir)?;
    fs::create_dir_all(&roaming_dir)?;

    let locked_hist = history_dir.join("screenz-000000000000000001-100x80.png");
    let unlocked_hist = history_dir.join("screenz-000000000000000002-100x80.png");
    let agent_png = agent_dir.join("agent-134116992000000000-100x80.png");
    let agent_json = agent_dir.join("agent-134116992000000000-100x80.json");
    let cfg = roaming_dir.join("config.txt");
    let trace = local_dir.join("trace.csv");
    let log = local_dir.join("screenz.log");
    let state = local_dir.join("screenz.state");
    let share_creds = local_dir.join("share-creds.dpapi");
    let share_creds_tmp = local_dir.join("share-creds.dpapi.1234.tmp");
    let share_state = local_dir.join("share-state.json");
    let share_state_part = local_dir.join("share-state.json.1234.0.part");
    let share_meta = history_dir.join("screenz-000000000000000002-100x80.png.share");
    fs::write(&locked_hist, b"locked-png")?;
    fs::write(&unlocked_hist, b"unlocked-png")?;
    fs::write(&share_meta, br#"{"id":"abc"}"#)?;
    fs::write(&agent_png, b"agent-png")?;
    fs::write(&agent_json, b"{}")?;
    fs::write(&cfg, b"history=on\n")?;
    fs::write(&trace, b"trace\n")?;
    fs::write(&log, b"log\n")?;
    fs::write(&state, b"state\n")?;
    fs::write(&share_creds, b"dpapi-blob")?;
    fs::write(&share_creds_tmp, b"dpapi-tmp")?;
    fs::write(&share_state, br#"{"shares":[]}"#)?;
    fs::write(&share_state_part, br#"{"shares":[]}"#)?;

    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&locked_hist)?;
    let res = uninstall_data_in(&local_dir, &roaming_dir, true);
    assert!(res.is_err(), "locked history file must return an error");
    assert!(
        !unlocked_hist.exists(),
        "unlocked history captures must still be removed"
    );
    assert!(
        !share_meta.exists(),
        "history share metadata must still be removed"
    );
    assert!(
        !agent_dir.exists(),
        "agent folder must still be removed despite history error"
    );
    assert!(!cfg.exists(), "config.txt must still be removed");
    assert!(!trace.exists(), "trace.csv must still be removed");
    assert!(!log.exists(), "screenz.log must still be removed");
    assert!(!state.exists(), "screenz.state must still be removed");
    assert!(
        !share_creds.exists(),
        "share-creds.dpapi must still be removed"
    );
    assert!(
        !share_creds_tmp.exists(),
        "share-creds.dpapi temp file must still be removed"
    );
    assert!(
        !share_state.exists(),
        "share-state.json must still be removed"
    );
    assert!(
        !share_state_part.exists(),
        "share-state.json part file must still be removed"
    );
    drop(lock);
    Ok(())
}

#[test]
fn uninstall_data_deletes_ocr_sidecars_and_parts_only_when_delete_all_is_true() -> Result<()> {
    let tmp = crate::history::files::Temp::new();
    let local_dir = tmp.0.join("local").join("Screenz");
    let roaming_dir = tmp.0.join("roaming").join("Screenz");
    let history_dir = local_dir.join("history");
    fs::create_dir_all(&history_dir)?;
    fs::create_dir_all(&roaming_dir)?;

    let png = history_dir.join("screenz-000000000000000005-100x80.png");
    let ocr = history_dir.join("screenz-000000000000000005-100x80.png.ocr");
    let ocr_busy = history_dir.join("screenz-000000000000000005-100x80.png.ocr.busy");
    let ocr_part = history_dir.join("screenz-000000000000000005-100x80.png.ocr.1234.0.part");
    let orphan_ocr = history_dir.join("screenz-000000000000000006-100x80.png.ocr");
    let orphan_busy = history_dir.join("screenz-000000000000000006-100x80.png.ocr.busy");
    fs::write(&png, b"png")?;
    fs::write(&ocr, b"ocr")?;
    fs::write(&ocr_busy, b"busy")?;
    fs::write(&ocr_part, b"part")?;
    fs::write(&orphan_ocr, b"orphan")?;
    fs::write(&orphan_busy, b"orphan-busy")?;

    // delete_all = false keeps everything intact.
    uninstall_data_in(&local_dir, &roaming_dir, false)?;
    assert!(
        png.exists()
            && ocr.exists()
            && ocr_busy.exists()
            && ocr_part.exists()
            && orphan_ocr.exists()
            && orphan_busy.exists()
    );

    // delete_all = true removes png, ocr, ocr.busy, ocr part, orphan ocr, and orphan busy.
    uninstall_data_in(&local_dir, &roaming_dir, true)?;
    assert!(!png.exists(), "capture png must be removed");
    assert!(!ocr.exists(), "capture .ocr must be removed");
    assert!(!ocr_busy.exists(), "capture .ocr.busy must be removed");
    assert!(!ocr_part.exists(), ".ocr .part must be removed");
    assert!(!orphan_ocr.exists(), "orphan .ocr must be removed");
    assert!(!orphan_busy.exists(), "orphan .ocr.busy must be removed");
    Ok(())
}

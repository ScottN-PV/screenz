use super::*;
use std::{
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, PWSTR},
};

const MAX_EXE: usize = 64 * 1024 * 1024;
const MAX_NOTICES: usize = 4 * 1024 * 1024;
const NOTICES_FILE: &str = "THIRD-PARTY-NOTICES.txt";
const LICENSE_FILE: &str = "LICENSE";
const CLI_FILE: &str = "screenz-cli.exe";
const READY_TICKS: u64 = 30 * 10_000_000;
#[cfg(not(feature = "setup-test"))]
const SETUP_TIMEOUT: Duration = Duration::from_secs(120);

windows::core::link!("kernel32.dll" "system" fn QueryUnbiasedInterruptTime(unbiasedtime: *mut u64) -> windows::core::BOOL);

fn unbiased_ticks() -> u64 {
    let mut ticks = 0u64;
    let _ = unsafe { QueryUnbiasedInterruptTime(&mut ticks) };
    ticks
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub(super) fn start(store: &Store, version: &str) -> Result<Child> {
    if crate::policy::current().disable_update_check {
        return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
    }
    let binary = installed_path()?;
    let (_lock, prior) = locked(&binary, MAX_EXE)?;
    let path = store.path.join("runner.exe");
    store.write("runner.exe", &prior)?;
    let (_runner, copy) = locked(&path, MAX_EXE)?;
    if prior != copy {
        return Err("unexpected update runner".into());
    }
    Ok(Command::new(path)
        .arg("--update-apply")
        .arg(version)
        .current_dir(system32_dir())
        .spawn()?)
}

fn shutting_down() -> bool {
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

fn open_resident_process() -> Option<HandleGuard> {
    unsafe {
        let hwnd = FindWindowW(identity::EDGE, None).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        OpenProcess(PROCESS_SYNCHRONIZE, false, pid)
            .ok()
            .map(HandleGuard)
    }
}

fn resident_responsive(old_proc: Option<&HandleGuard>) -> bool {
    unsafe {
        if let Some(h) = old_proc
            && WaitForSingleObject(h.0, 0) == WAIT_OBJECT_0
        {
            return false;
        }
        let Ok(hwnd) = FindWindowW(identity::EDGE, identity::TITLE) else {
            return false;
        };
        let mut ignored = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            500,
            Some(&mut ignored),
        ) != LRESULT(0)
    }
}

fn instance_running() -> bool {
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, identity::INSTANCE)
            .map(|h| CloseHandle(h))
            .is_ok()
    }
}

fn wait_old_exit(old_proc: Option<&HandleGuard>, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    if let Some(h) = old_proc {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u32::MAX as u128) as u32;
        if unsafe { WaitForSingleObject(h.0, ms) } != WAIT_OBJECT_0 {
            return false;
        }
    }
    loop {
        if !instance_running() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
}

fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut slashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else if ch == '"' {
            for _ in 0..slashes * 2 + 1 {
                out.push('\\');
            }
            out.push('"');
            slashes = 0;
        } else {
            for _ in 0..slashes {
                out.push('\\');
            }
            slashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..slashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

fn wait_job_empty(job: HANDLE, limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let ok = unsafe {
            QueryInformationJobObject(
                Some(job),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
            .is_ok()
        };
        if !ok || info.ActiveProcesses == 0 || Instant::now() >= deadline {
            break;
        }
        sleep(Duration::from_millis(100));
    }
}

// Create setup.exe suspended, assign it to a job without KILL_ON_JOB_CLOSE so a
// successfully launched Screenz survives job close, then resume. Only a timeout
// terminates the entire job (including Inno Setup's second process).
fn run_setup_in_job(setup: &Path, args: &[String], cwd: &Path, limit: Duration) -> Result<bool> {
    let job = HandleGuard(unsafe { CreateJobObjectW(None, None)? });
    let mut cmdline = quote_arg(&setup.to_string_lossy());
    for a in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_arg(a));
    }
    let mut wide: Vec<u16> = cmdline.encode_utf16().chain([0]).collect();
    let app = HSTRING::from(setup.as_os_str());
    let dir = HSTRING::from(cwd.as_os_str());
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            &app,
            Some(PWSTR(wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED,
            None,
            &dir,
            &si,
            &mut pi,
        )?;
    }
    let proc = HandleGuard(pi.hProcess);
    let thread = HandleGuard(pi.hThread);
    if let Err(e) = unsafe { AssignProcessToJobObject(job.0, proc.0) } {
        unsafe {
            let _ = TerminateProcess(proc.0, 1);
            let _ = WaitForSingleObject(proc.0, 5000);
        }
        return Err(e.into());
    }
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        let err = std::io::Error::last_os_error();
        unsafe {
            let _ = TerminateJobObject(job.0, 1);
        }
        wait_job_empty(job.0, Duration::from_secs(5));
        return Err(err.into());
    }
    drop(thread);

    let deadline = Instant::now() + limit;
    loop {
        let wait = unsafe { WaitForSingleObject(proc.0, 100) };
        if wait == WAIT_OBJECT_0 {
            let mut code = 1u32;
            let ok = unsafe { GetExitCodeProcess(proc.0, &mut code) }.is_ok() && code == 0;
            return Ok(ok);
        }
        if Instant::now() >= deadline {
            crate::log::record("update setup timed out; terminating job");
            unsafe {
                let _ = TerminateJobObject(job.0, 1);
            }
            wait_job_empty(job.0, Duration::from_secs(10));
            return Ok(false);
        }
    }
}

fn process_image_path(handle: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

fn terminate_installed_processes(binary: &Path) {
    let self_pid = std::process::id();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    let _snap = HandleGuard(snap);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return;
    }
    loop {
        let pid = entry.th32ProcessID;
        if pid != 0 && pid != self_pid {
            let access =
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
            if let Ok(raw) = unsafe { OpenProcess(access, false, pid) } {
                let proc = HandleGuard(raw);
                if process_image_path(proc.0).is_some_and(|p| same_path(&p, binary)) {
                    crate::log::record(format!("update terminating hung process pid={pid}"));
                    unsafe {
                        let _ = TerminateProcess(proc.0, 1);
                        let _ = WaitForSingleObject(proc.0, 5000);
                    }
                }
            }
        }
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
}

fn has_installed_process(binary: &Path) -> bool {
    let self_pid = std::process::id();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return false;
    };
    let _snap = HandleGuard(snap);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return false;
    }
    loop {
        let pid = entry.th32ProcessID;
        if pid != 0
            && pid != self_pid
            && let Ok(raw) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        {
            let proc = HandleGuard(raw);
            if process_image_path(proc.0).is_some_and(|p| same_path(&p, binary)) {
                return true;
            }
        }
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            return false;
        }
    }
}

fn stop_failed_start(binary: &Path) {
    unsafe {
        if let Ok(hwnd) = FindWindowW(identity::EDGE, None) {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while (instance_running() || has_installed_process(binary)) && Instant::now() < deadline {
        sleep(Duration::from_millis(100));
    }
    // Always terminate processes still running from the installed exe, even if
    // the failed new version hung before creating the instance mutex.
    terminate_installed_processes(binary);
    let extra = Instant::now() + Duration::from_secs(3);
    while (instance_running() || has_installed_process(binary)) && Instant::now() < extra {
        sleep(Duration::from_millis(100));
    }
}

fn restore_uninstall_version(binary: &Path) {
    use windows::Win32::System::Registry::*;
    let key_path = HSTRING::from(identity::UNINSTALL_KEY);
    let mut key = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &key_path,
            Some(0),
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut key,
        )
    }
    .is_err()
    {
        return;
    }
    let result = (|| -> Result<()> {
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let mut kind = REG_VALUE_TYPE::default();
        unsafe {
            RegQueryValueExW(
                key,
                &HSTRING::from("InstallLocation"),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .ok()?;
        }
        if kind != REG_SZ {
            return Ok(());
        }
        let len = (bytes as usize / 2).min(buf.len());
        let loc = String::from_utf16_lossy(&buf[..len])
            .trim_end_matches('\0')
            .to_owned();
        if !same_path(&PathBuf::from(loc).join("screenz.exe"), binary) {
            return Ok(());
        }
        let version: Vec<u16> = env!("CARGO_PKG_VERSION")
            .encode_utf16()
            .chain([0])
            .collect();
        let raw =
            unsafe { std::slice::from_raw_parts(version.as_ptr().cast::<u8>(), version.len() * 2) };
        unsafe {
            RegSetValueExW(
                key,
                &HSTRING::from("DisplayVersion"),
                Some(0),
                REG_SZ,
                Some(raw),
            )
            .ok()?;
        }
        Ok(())
    })();
    unsafe {
        let _ = RegCloseKey(key);
    }
    if let Err(e) = result {
        crate::log::record(format!("update uninstall version restore: {e}"));
    }
}

const NOTICES_RETRY_TIMEOUT: Duration = Duration::from_secs(3);

fn replace_retry_for(path: &Path, bytes: &[u8], timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match replace(path, bytes) {
            Ok(()) => return Ok(()),
            Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
}

fn replace_retry(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_retry_for(path, bytes, Duration::from_secs(30))
}

fn clear_readonly(path: &Path) {
    let wide = HSTRING::from(path.as_os_str());
    unsafe {
        let attrs = GetFileAttributesW(&wide);
        if attrs != INVALID_FILE_ATTRIBUTES
            && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
            && attrs & FILE_ATTRIBUTE_READONLY.0 != 0
        {
            let next = attrs & !FILE_ATTRIBUTE_READONLY.0;
            let flags = if next == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                FILE_FLAGS_AND_ATTRIBUTES(next)
            };
            let _ = SetFileAttributesW(&wide, flags);
        }
    }
}

fn setup_timeout(store: &Store) -> Duration {
    #[cfg(feature = "setup-test")]
    {
        if store.path.join("test-short-timeout").exists() {
            store.remove("test-short-timeout");
            return Duration::from_secs(4);
        }
        Duration::from_secs(35)
    }
    #[cfg(not(feature = "setup-test"))]
    {
        let _ = store;
        SETUP_TIMEOUT
    }
}

struct CompanionBackup {
    notices: Option<Vec<u8>>,
    license: Option<Vec<u8>>,
    cli: Option<Vec<u8>>,
}

impl CompanionBackup {
    fn capture(binary: &Path) -> Self {
        Self {
            notices: locked(&binary.with_file_name(NOTICES_FILE), MAX_NOTICES)
                .ok()
                .map(|(_, b)| b),
            license: locked(&binary.with_file_name(LICENSE_FILE), MAX_NOTICES)
                .ok()
                .map(|(_, b)| b),
            cli: locked(&binary.with_file_name(CLI_FILE), MAX_EXE)
                .ok()
                .map(|(_, b)| b),
        }
    }
}

fn displace_locked_cli(target: &Path) -> Option<PathBuf> {
    let old = target.with_file_name(format!("{CLI_FILE}.old"));
    let _ = fs::remove_file(&old);
    let moved = unsafe {
        MoveFileExW(
            &HSTRING::from(target.as_os_str()),
            &HSTRING::from(old.as_os_str()),
            MOVEFILE_REPLACE_EXISTING,
        )
    };
    if moved.is_ok() {
        return Some(old);
    }
    let unique = target.with_file_name(format!("{CLI_FILE}.{}.old", std::process::id()));
    let moved_unique = unsafe {
        MoveFileExW(
            &HSTRING::from(target.as_os_str()),
            &HSTRING::from(unique.as_os_str()),
            MOVEFILE_REPLACE_EXISTING,
        )
    };
    moved_unique.is_ok().then_some(unique)
}

fn restore_displaced_cli(backup: &Path, target: &Path) {
    if !target.exists() && backup.exists() {
        let _ = unsafe {
            MoveFileExW(
                &HSTRING::from(backup.as_os_str()),
                &HSTRING::from(target.as_os_str()),
                MOVEFILE_REPLACE_EXISTING,
            )
        };
    }
}

fn restore_cli_with_displacement(
    target: &Path,
    bytes: &[u8],
    replace_fn: impl Fn(&Path, &[u8]) -> Result<()>,
) {
    if let Err(e) = replace_fn(target, bytes) {
        // A running screenz-cli.exe cannot be overwritten in-place, but Windows
        // allows renaming a running executable aside so rollback still succeeds.
        let Some(backup) = displace_locked_cli(target) else {
            crate::log::record(format!("update restore {CLI_FILE}: {e}"));
            return;
        };
        if let Err(e2) = replace_fn(target, bytes) {
            restore_displaced_cli(&backup, target);
            crate::log::record(format!("update restore {CLI_FILE}: {e2}"));
        } else {
            let _ = fs::remove_file(&backup);
        }
    }
}

fn restore_companion(binary: &Path, name: &str, max: usize, prior: Option<&[u8]>) {
    if let Some(bytes) = prior {
        let target = binary.with_file_name(name);
        if !locked(&target, max).is_ok_and(|(_, b)| b == bytes) {
            clear_readonly(&target);
            if name == CLI_FILE {
                restore_cli_with_displacement(&target, bytes, |p, b| {
                    replace_retry_for(p, b, NOTICES_RETRY_TIMEOUT)
                });
            } else if let Err(e) = replace_retry_for(&target, bytes, NOTICES_RETRY_TIMEOUT) {
                crate::log::record(format!("update restore {name}: {e}"));
            }
        }
    }
}

#[cfg(test)]
fn restore_notices(binary: &Path, prior_notices: Option<&[u8]>) {
    restore_companion(binary, NOTICES_FILE, MAX_NOTICES, prior_notices);
}

fn rollback_files(
    binary: &Path,
    prior: &[u8],
    companions: &CompanionBackup,
    only_if_changed: bool,
) {
    let exe_changed = !only_if_changed || !locked(binary, MAX_EXE).is_ok_and(|(_, b)| b == prior);
    if exe_changed {
        if let Err(e) = replace_retry(binary, prior) {
            crate::log::record(format!("update restore: {e}"));
        } else {
            restore_uninstall_version(binary);
        }
    }
    restore_companion(
        binary,
        NOTICES_FILE,
        MAX_NOTICES,
        companions.notices.as_deref(),
    );
    restore_companion(
        binary,
        LICENSE_FILE,
        MAX_NOTICES,
        companions.license.as_deref(),
    );
    restore_companion(binary, CLI_FILE, MAX_EXE, companions.cli.as_deref());
}

pub(super) fn run(version: &str) -> Result<()> {
    crate::log::attach();
    if crate::policy::current().disable_update_check {
        return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
    }
    let Some(_guard) = try_update_mutex()? else {
        return Err("update already running".into());
    };
    keep_mta_alive()?;
    let _com = Apartment::new(COINIT_MULTITHREADED)?;
    let store = Store::open()?;
    if !same_path(&std::env::current_exe()?, &store.path.join("runner.exe")) {
        return Err("invalid runner path".into());
    }
    // Keep the verified package open without write sharing until setup has started and exited.
    let (release, package) = store.ready()?;
    if version != release.version {
        return Err("update changed".into());
    }
    let binary = installed_path()?;
    let prior = locked(&binary, MAX_EXE)?.1;
    let companions = CompanionBackup::capture(&binary);
    if prior != locked(&std::env::current_exe()?, MAX_EXE)?.1 {
        return Err("installation changed".into());
    }
    store.write("previous.exe", &prior)?;
    store.write("ready", b"")?;
    if shutting_down() {
        return Err("sign-out".into());
    }
    let old_proc = open_resident_process();
    #[cfg_attr(not(feature = "setup-test"), allow(unused_mut))]
    let mut args = vec![
        "/VERYSILENT".into(),
        "/SUPPRESSMSGBOXES".into(),
        "/NORESTART".into(),
        "/SP-".into(),
        "/SCREENZUPDATE=1".into(),
    ];
    #[cfg(feature = "setup-test")]
    args.push(format!(
        "/LOG={}",
        store.path.join("setup-apply.log").display()
    ));
    let timeout = setup_timeout(&store);
    let setup_ok = match run_setup_in_job(
        &store.path.join("setup.exe"),
        &args,
        &system32_dir(),
        timeout,
    ) {
        Ok(ok) => ok,
        Err(e) => {
            crate::log::record(format!("update setup launch: {e}"));
            false
        }
    };
    drop(package);

    // No early `?` returns below this point: restore and final restart must always run.
    if setup_ok {
        // Measure 30 seconds with unbiased interrupt time so system sleep does not count.
        let start = unbiased_ticks();
        loop {
            if store
                .read_shared("ready", 64)
                .is_ok_and(|v| v == version.as_bytes())
            {
                store.clean();
                return Ok(());
            }
            // Do not roll back or block a version if Windows is signing out.
            if shutting_down() {
                return Ok(());
            }
            if unbiased_ticks().saturating_sub(start) >= READY_TICKS {
                break;
            }
            sleep(Duration::from_millis(100));
        }
        let mut bad = store.read("blocked", 1024).unwrap_or_default();
        if !std::str::from_utf8(&bad)
            .unwrap_or("")
            .lines()
            .any(|s| s == version)
        {
            bad.extend(format!("{version}\n").as_bytes());
            if let Err(e) = store.write("blocked", &bad) {
                crate::log::record(format!("update blocked write: {e}"));
            }
        }
        store.clean_blocked();
    }
    if let Err(e) = store.write("failed", version.as_bytes()) {
        crate::log::record(format!("update failed write: {e}"));
    }
    if !setup_ok {
        let unchanged = locked(&binary, MAX_EXE).is_ok_and(|(_, b)| b == prior);
        if unchanged && resident_responsive(old_proc.as_ref()) {
            // Re-check briefly in case setup just sent WM_CLOSE before timing out.
            sleep(Duration::from_millis(500));
            if resident_responsive(old_proc.as_ref()) {
                return Err("setup declined".into());
            }
        }
        // Wait for a slow-closing old copy to finish exiting before restoring/restarting.
        if !wait_old_exit(old_proc.as_ref(), Duration::from_secs(20)) {
            if unchanged && resident_responsive(old_proc.as_ref()) {
                return Err("setup declined".into());
            }
            stop_failed_start(&binary);
        }
        rollback_files(&binary, &prior, &companions, true);
    } else {
        stop_failed_start(&binary);
        rollback_files(&binary, &prior, &companions, false);
    }
    if !shutting_down() && !instance_running() {
        let mut restart = Command::new(&binary);
        restart.arg("--background");
        if let Some(dir) = binary.parent() {
            restart.current_dir(dir);
        }
        if let Err(e) = restart.spawn() {
            crate::log::record(format!("update restart: {e}"));
        }
    }
    Err("update failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbiased_clock_advances_monotonically() {
        let a = unbiased_ticks();
        sleep(Duration::from_millis(20));
        let b = unbiased_ticks();
        assert!(b > a);
    }

    #[test]
    fn shared_read_and_retry_write_never_fail_under_contention() -> Result<()> {
        let dir = crate::history::files::Temp::new();
        let store = Store {
            _guard: Folder::open(&dir.0)?,
            path: dir.0.clone(),
        };
        store.write("ready", b"")?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let p = dir.0.clone();
        let reader = std::thread::spawn(move || {
            let s = Store {
                _guard: Folder::open(&p).unwrap(),
                path: p,
            };
            while !flag.load(std::sync::atomic::Ordering::Acquire) {
                let _ = s.read_shared("ready", 64);
            }
        });
        for i in 0..40 {
            let v = format!("0.10.{i}");
            store.write_retry("ready", v.as_bytes(), Duration::from_secs(5))?;
            assert_eq!(store.read_shared("ready", 64)?, v.as_bytes());
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
        reader.join().unwrap();
        Ok(())
    }

    #[test]
    fn rollback_restores_exe_and_third_party_notices() -> Result<()> {
        let dir = crate::history::files::Temp::new();
        let binary = dir.0.join("screenz.exe");
        let notices = dir.0.join(NOTICES_FILE);
        let license = dir.0.join(LICENSE_FILE);
        let cli = dir.0.join(CLI_FILE);
        let prior_exe = b"old-screenz-0.13.0";
        let prior_notices = b"old-notices-0.13.0";
        let prior_license = b"old-license-gpl3";
        let prior_cli = b"old-cli-0.13.0";
        let companions = CompanionBackup {
            notices: Some(prior_notices.to_vec()),
            license: Some(prior_license.to_vec()),
            cli: Some(prior_cli.to_vec()),
        };
        fs::write(&binary, b"new-broken-0.13.1")?;
        fs::write(&notices, b"new-notices-0.13.1")?;
        fs::write(&license, b"new-license-0.13.1")?;
        fs::write(&cli, b"new-cli-0.13.1")?;

        rollback_files(&binary, prior_exe, &companions, false);
        assert_eq!(fs::read(&binary)?, prior_exe);
        assert_eq!(fs::read(&notices)?, prior_notices);
        assert_eq!(fs::read(&license)?, prior_license);
        assert_eq!(fs::read(&cli)?, prior_cli);

        // Even when exe was unchanged on a failed setup, modified read-only notices are still restored.
        fs::write(&notices, b"partial-new-notices")?;
        let mut perms = fs::metadata(&notices)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&notices, perms)?;
        rollback_files(&binary, prior_exe, &companions, true);
        assert_eq!(fs::read(&binary)?, prior_exe);
        assert_eq!(fs::read(&notices)?, prior_notices);

        // A locked notices file stops retrying within the 3 s limit so rollback restarts quickly.
        fs::write(&notices, b"locked-new-notices")?;
        let _lock = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&notices)?;
        let t0 = Instant::now();
        restore_notices(&binary, Some(prior_notices));
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(6),
            "expected ~3 s retry limit, got {elapsed:?}"
        );

        // A running screenz-cli.exe holds READ + DELETE sharing (blocking in-place overwrite,
        // allowing rename); rollback must displace it aside and restore the prior CLI binary.
        fs::write(&cli, b"running-new-cli-0.14.0")?;
        let cli_lock = OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
            .open(&cli)?;
        restore_companion(&binary, CLI_FILE, MAX_EXE, Some(prior_cli));
        assert_eq!(fs::read(&cli)?, prior_cli);
        drop(cli_lock);
        let _ = fs::remove_file(dir.0.join(format!("{CLI_FILE}.old")));

        // If replacement fails after displacing screenz-cli.exe to .old, the displaced .old
        // backup must be renamed back into place rather than deleted.
        let running_bytes = b"still-present-cli-0.14.0";
        fs::write(&cli, running_bytes)?;
        restore_cli_with_displacement(&cli, prior_cli, |_, _| Err("simulated write error".into()));
        assert_eq!(fs::read(&cli)?, running_bytes);
        assert!(!dir.0.join(format!("{CLI_FILE}.old")).exists());
        Ok(())
    }
}

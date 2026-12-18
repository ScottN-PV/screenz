//! Only a resident instance arms recovery. Each child carries its last three
//! start times, including starts that failed before the UI was ready.
use crate::{Result, log};
use std::{
    os::windows::ffi::OsStrExt,
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        System::{
            Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter},
            SystemInformation::GetTickCount64,
            Threading::*,
        },
    },
    core::{PCWSTR, PWSTR},
};

const WINDOW: u64 = 600_000;
const OFF: u8 = 0;
const ON: u8 = 1;
const QUERY: u8 = 2;
static STATE: AtomicU8 = AtomicU8::new(OFF);
static PLAN: OnceLock<Plan> = OnceLock::new();

#[derive(Default, Debug)]
pub struct Chain {
    starts: Vec<u64>,
    reason: Option<String>,
}

pub fn resident_mode(
    mode: Option<&str>,
    args: impl Iterator<Item = String>,
) -> Result<Option<Chain>> {
    match mode {
        None => Ok(Some(Chain::default())),
        Some("--recover") => Chain::receive(args, |pid| {
            wait_for_exit(pid)?;
            Ok(unsafe { GetTickCount64() })
        })
        .map(Some),
        _ => Ok(None),
    }
}

impl Chain {
    pub fn recovered(&self) -> bool {
        self.reason.is_some()
    }
    fn receive(
        mut args: impl Iterator<Item = String>,
        after_exit: impl FnOnce(u32) -> Result<u64>,
    ) -> Result<Self> {
        let pid = args.next().ok_or("missing process")?.parse()?;
        let reason = args.next().ok_or("missing reason")?;
        if !matches!(reason.as_str(), "panic" | "exception") {
            return Err("invalid reason".into());
        }
        let mut starts = args
            .map(|s| s.parse::<u64>())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if starts.len() > 3 || !starts.is_sorted() {
            return Err("invalid recovery chain".into());
        }
        let now = after_exit(pid)?;
        starts.retain(|&t| now.saturating_sub(t) < WINDOW);
        if starts.len() >= 3 || starts.last().is_some_and(|&t| t > now) {
            return Err("invalid recovery times".into());
        }
        starts.push(now);
        Ok(Self {
            starts,
            reason: Some(reason),
        })
    }

    fn allowed(&self, now: u64) -> bool {
        self.starts.len() < 3 || now.saturating_sub(self.starts[0]) >= WINDOW
    }

    fn recovery_line(&self, reason: &str) -> Line {
        let mut args = format!("screenz.exe --recover {} {reason}", std::process::id());
        for t in &self.starts {
            args.push_str(&format!(" {t}"));
        }
        command(&args)
    }
    pub fn arm(self) -> Result<()> {
        let panic = self.recovery_line("panic");
        let exception = self.recovery_line("exception");
        let plan = Plan::new(self, panic, exception)?;
        plan.install();
        Ok(())
    }
}

fn wait_for_exit(pid: u32) -> Result<()> {
    unsafe {
        let handle = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => h,
            Err(e) if e.code() == E_INVALIDARG => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let wait = WaitForSingleObject(handle, 30000);
        let _ = CloseHandle(handle);
        if wait != WAIT_OBJECT_0 {
            return Err("previous instance did not exit".into());
        }
    }
    Ok(())
}

pub fn report() {
    if let Some(plan) = PLAN.get()
        && let Some(reason) = &plan.chain.reason
    {
        log::record(format!(
            "restart reason={reason} count={}",
            plan.chain.starts.len()
        ));
    }
}

type Line = [u16; 160];
fn command(s: &str) -> Line {
    let mut line = [0; 160];
    for (out, c) in line.iter_mut().zip(s.encode_utf16()) {
        *out = c
    }
    line
}

struct Plan {
    exe: Vec<u16>,
    chain: Chain,
    panic: Line,
    exception: Line,
}

impl Plan {
    fn new(chain: Chain, panic: Line, exception: Line) -> Result<Self> {
        let exe = std::env::current_exe()?
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        Ok(Self {
            exe,
            chain,
            panic,
            exception,
        })
    }

    fn install(self) {
        if PLAN.set(self).is_ok() {
            STATE.store(ON, Ordering::Release);
            unsafe {
                SetUnhandledExceptionFilter(Some(exception));
            }
        }
    }

    fn launch(&self, mut line: Line) {
        crate::tray::remove();
        if !self.chain.allowed(unsafe { GetTickCount64() }) {
            log::end(format_args!("restart limit reached (3 in 10 minutes)"));
            return;
        }
        let mut child = PROCESS_INFORMATION::default();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        unsafe {
            if CreateProcessW(
                PCWSTR(self.exe.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                None,
                &startup,
                &mut child,
            )
            .is_ok()
            {
                let _ = CloseHandle(child.hThread);
                let _ = CloseHandle(child.hProcess);
            } else {
                log::end(format_args!("restart failed"));
            }
        }
    }
}

fn take(state: &AtomicU8) -> Option<&'static Plan> {
    if state.swap(OFF, Ordering::AcqRel) == ON {
        PLAN.get()
    } else {
        None
    }
}

pub fn panic() {
    if let Some(plan) = take(&STATE) {
        plan.launch(plan.panic);
    }
}

unsafe extern "system" fn exception(_: *const EXCEPTION_POINTERS) -> i32 {
    if let Some(plan) = take(&STATE) {
        plan.launch(plan.exception);
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), 1);
        }
    }
    1
}

pub fn shutdown() {
    STATE.store(OFF, Ordering::Release);
}
pub fn query(ending: bool) {
    let (from, to) = if ending { (ON, QUERY) } else { (QUERY, ON) };
    let _ = STATE.compare_exchange(from, to, Ordering::AcqRel, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_exits_never_restart() {
        for mode in ["--smoke", "--bench-paths", "--trace-summary"] {
            assert!(
                resident_mode(Some(mode), std::iter::empty())
                    .unwrap()
                    .is_none()
            );
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "restart::tests::exit_child"])
            .env("SCREENZ_EXIT_TEST", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[test]
    fn exit_child() -> Result<()> {
        if std::env::var_os("SCREENZ_EXIT_TEST").is_none() {
            return Ok(());
        }
        use windows::Win32::UI::WindowsAndMessaging::*;
        let mut app = crate::App::new(screenz_win::QpcClock::new()?, true)?;
        let send = |hwnd, msg, param| unsafe { SendMessageW(hwnd, msg, Some(WPARAM(param)), None) };
        STATE.store(ON, Ordering::Release);
        app.tab.queue_command(crate::tray::Command::Quit);
        app.idle_step(false)?;
        assert!(app.quit);
        assert_eq!(STATE.load(Ordering::Acquire), OFF);
        STATE.store(ON, Ordering::Release);
        unsafe {
            PostQuitMessage(0);
        }
        app.pump.step(&mut app.engine, std::time::Duration::ZERO)?;
        assert_eq!(STATE.load(Ordering::Acquire), OFF);
        STATE.store(ON, Ordering::Release);
        send(app.tab.hwnd, WM_CLOSE, 0);
        assert_eq!(STATE.load(Ordering::Acquire), OFF);
        STATE.store(ON, Ordering::Release);
        send(app.tab.hwnd, WM_QUERYENDSESSION, 0);
        assert_eq!(STATE.load(Ordering::Acquire), QUERY);
        send(app.tab.hwnd, WM_ENDSESSION, 0);
        assert_eq!(STATE.load(Ordering::Acquire), ON);
        send(app.tab.hwnd, WM_ENDSESSION, 1);
        assert_eq!(STATE.load(Ordering::Acquire), OFF);
        crate::update::ending(false);
        Ok(())
    }
    #[test]
    fn rolling_limit_includes_startup_crashes() {
        fn next(chain: &Chain, now: u64) -> Result<Chain> {
            let line = chain.recovery_line("panic");
            let args = String::from_utf16(&line[..line.iter().position(|c| *c == 0).unwrap()])?;
            Chain::receive(args.split_whitespace().skip(2).map(str::to_owned), |pid| {
                assert_eq!(pid, std::process::id());
                Ok(now)
            })
        }
        let mut chain = Chain::default();
        for now in [10, 100, 500] {
            assert!(chain.allowed(now));
            chain = next(&chain, now).unwrap();
        }
        assert!(!chain.allowed(WINDOW + 9));
        assert!(next(&chain, WINDOW + 9).is_err());
        assert!(chain.allowed(WINDOW + 10));
        chain = next(&chain, WINDOW + 10).unwrap();
        assert_eq!(chain.starts, [100, 500, WINDOW + 10]);
        assert!(!chain.allowed(WINDOW + 99));
    }

    fn marker() -> Option<std::path::PathBuf> {
        let pid = std::env::var("SCREENZ_TEST_RECOVERY")
            .ok()?
            .parse::<u32>()
            .ok()?;
        Some(std::env::temp_dir().join(format!("screenz-restart-{pid}")))
    }

    fn test_icon() -> crate::tab::Tab {
        let mut tab = crate::tab::Tab::new(
            screenz_win::QpcClock::new().unwrap(),
            crate::Config::default(),
            true,
        )
        .unwrap();
        tab.add_tray();
        crate::tray::assert_icon(tab.hwnd, true);
        tab
    }
    #[test]
    fn panic_child() {
        let Some(marker) = marker() else { return };
        let tab = std::env::var_os("SCREENZ_TEST_ICON").map(|_| test_icon());
        let hwnd = tab.as_ref().map_or(0, |t| t.hwnd.0 as usize);
        std::fs::write(marker, format!("{} {hwnd}", std::process::id())).unwrap();
        let cmd = command("screenz.exe --exact restart::tests::replacement_child");
        Plan::new(Chain::default(), cmd, cmd).unwrap().install();
        crate::safety::install_panic_hook();
        if std::env::var_os("SCREENZ_TEST_EXCEPTION").is_some() {
            unsafe {
                windows::Win32::System::Diagnostics::Debug::RaiseException(0xe0000099, 0, None);
            }
            std::process::exit(3);
        }
        panic!("isolated startup panic");
    }

    #[test]
    fn replacement_child() {
        let Some(marker) = marker() else { return };
        let data = std::fs::read_to_string(&marker).unwrap();
        let (pid, icon) = data.split_once(' ').unwrap();
        wait_for_exit(pid.parse().unwrap()).unwrap();
        let old = icon.parse::<usize>().unwrap();
        if old != 0 {
            crate::tray::assert_icon(HWND(old as _), false);
            let tab = test_icon();
            let hwnd = tab.hwnd;
            drop(tab);
            crate::tray::assert_icon(hwnd, false);
        }
        std::fs::write(marker, "restarted").unwrap();
    }

    #[test]
    fn panic_restarts_after_exit_in_isolation() {
        run_child(false, false);
    }
    #[test]
    #[ignore = "uses temporary Explorer icons in isolated test processes"]
    fn fault_removes_icon_before_replacement() {
        run_child(true, false);
        run_child(true, true);
    }
    fn run_child(icon: bool, exception: bool) {
        let marker = std::env::temp_dir().join(format!("screenz-restart-{}", std::process::id()));
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        if icon {
            cmd.env("SCREENZ_TEST_ICON", "1");
        }
        if exception {
            cmd.env("SCREENZ_TEST_EXCEPTION", "1");
        }
        let child = cmd
            .args(["--exact", "restart::tests::panic_child"])
            .env("SCREENZ_TEST_RECOVERY", std::process::id().to_string())
            .output()
            .unwrap();
        assert!(!child.status.success());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::fs::read_to_string(&marker).as_deref().ok() != Some("restarted") {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        std::fs::remove_file(marker).unwrap();
    }
}

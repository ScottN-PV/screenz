//! Only an explicit menu selection may change HKCU\...\Run\Screenz.
use crate::Result;
use std::{os::windows::ffi::OsStrExt, path::Path};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVAL: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = crate::identity::TITLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Off,
    On,
    Disabled,
    Unavailable,
}

trait Registry {
    fn command(&self) -> Result<Option<Vec<u16>>>;
    fn approval(&self) -> Result<Option<Vec<u8>>>;
    fn set(&mut self, command: Option<&[u16]>) -> Result<()>;
}

struct CurrentUser;

fn read(key: PCWSTR, kind: REG_ROUTINE_FLAGS, bytes: &mut [u8]) -> Result<Option<usize>> {
    let mut len = bytes.len() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            NAME,
            kind,
            None,
            Some(bytes.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    result.ok()?;
    Ok(Some(len as usize))
}

impl Registry for CurrentUser {
    fn command(&self) -> Result<Option<Vec<u16>>> {
        let mut bytes = [0; 522];
        let Some(len) = read(RUN, RRF_RT_REG_SZ, &mut bytes)? else {
            return Ok(None);
        };
        if len % 2 != 0 {
            return Err("invalid startup command".into());
        }
        Ok(Some(
            bytes[..len]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect(),
        ))
    }
    fn approval(&self) -> Result<Option<Vec<u8>>> {
        let mut bytes = [0; 12];
        Ok(read(APPROVAL, RRF_RT_REG_BINARY, &mut bytes)?.map(|n| bytes[..n].to_vec()))
    }
    #[cfg(not(test))]
    fn set(&mut self, command: Option<&[u16]>) -> Result<()> {
        let result = unsafe {
            match command {
                Some(value) => RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN,
                    NAME,
                    REG_SZ.0,
                    Some(value.as_ptr().cast()),
                    size_of_val(value) as u32,
                ),
                None => RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME),
            }
        };
        result.ok()?;
        Ok(())
    }
    #[cfg(test)]
    fn set(&mut self, _: Option<&[u16]>) -> Result<()> {
        panic!("real registry writes are forbidden in tests")
    }
}

fn quoted(path: &Path) -> Result<Vec<u16>> {
    let mut cmd = vec![34];
    cmd.extend(path.as_os_str().encode_wide());
    cmd.push(34);
    cmd.extend(" --background".encode_utf16());
    if cmd.len() > 260 {
        return Err("startup command exceeds 260 characters".into());
    }
    cmd.push(0);
    Ok(cmd)
}

fn status(reg: &impl Registry, command: &[u16]) -> Result<Status> {
    let Some(actual) = reg.command()? else {
        return Ok(Status::Off);
    };
    if actual != command {
        return Ok(Status::Off);
    }
    // Explorer owns this undocumented field. Never alter it or assume
    // that an unknown version permits startup.
    Ok(match reg.approval()?.as_deref() {
        None => Status::On,
        Some([2 | 6, 0, 0, 0, _, _, _, _, _, _, _, _]) => Status::On,
        Some([3 | 7, 0, 0, 0, _, _, _, _, _, _, _, _]) => Status::Disabled,
        _ => Status::Unavailable,
    })
}

fn change(reg: &mut impl Registry, cmd: &[u16], shown: Status) -> Result<Status> {
    let current = status(reg, cmd)?;
    if current != shown {
        return Err("startup status changed while menu was open".into());
    }
    match current {
        Status::On => reg.set(None)?,
        Status::Off => reg.set(Some(cmd))?,
        other => return Ok(other),
    }
    status(reg, cmd)
}

pub fn current() -> Status {
    std::env::current_exe()
        .map_err(Into::into)
        .and_then(|path| status(&CurrentUser, &quoted(&path)?))
        .unwrap_or_else(|err| {
            crate::log::recovered(format!("startup state: {err}"));
            Status::Unavailable
        })
}
pub fn toggle(shown: Status) -> Status {
    std::env::current_exe()
        .map_err(Into::into)
        .and_then(|path| change(&mut CurrentUser, &quoted(&path)?, shown))
        .unwrap_or_else(|err| {
            crate::log::recovered(format!("startup setting: {err}"));
            Status::Unavailable
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Mock {
        value: Option<Vec<u16>>,
        flag: Option<u8>,
        writes: usize,
    }
    impl Registry for Mock {
        fn command(&self) -> Result<Option<Vec<u16>>> {
            Ok(self.value.clone())
        }
        fn approval(&self) -> Result<Option<Vec<u8>>> {
            Ok(self.flag.map(|x| {
                let mut b = vec![0; 12];
                b[0] = x;
                b
            }))
        }
        fn set(&mut self, command: Option<&[u16]>) -> Result<()> {
            self.writes += 1;
            self.value = command.map(Vec::from);
            Ok(())
        }
    }

    #[test]
    fn menu_reads_are_passive_and_only_clicks_change_the_named_value() {
        let cmd = quoted(Path::new(r"C:\Apps é\Screenz.exe")).unwrap();
        assert_eq!(
            String::from_utf16(&cmd).unwrap(),
            "\"C:\\Apps é\\Screenz.exe\" --background\0"
        );
        let mut reg = Mock::default();
        assert_eq!(status(&reg, &cmd).unwrap(), Status::Off);
        assert_eq!(reg.writes, 0);
        assert_eq!(change(&mut reg, &cmd, Status::Off).unwrap(), Status::On);
        assert_eq!(reg.value.as_ref(), Some(&cmd));
        for (flag, expected) in [
            (2, Status::On),
            (3, Status::Disabled),
            (6, Status::On),
            (7, Status::Disabled),
            (9, Status::Unavailable),
        ] {
            reg.flag = Some(flag);
            assert_eq!(status(&reg, &cmd).unwrap(), expected);
            if expected != Status::On {
                assert!(change(&mut reg, &cmd, Status::On).is_err());
                assert_eq!(change(&mut reg, &cmd, expected).unwrap(), expected);
            }
        }
        assert_eq!(reg.writes, 1);
        reg.flag = None;
        assert_eq!(change(&mut reg, &cmd, Status::On).unwrap(), Status::Off);
        assert!(reg.value.is_none());
        assert_eq!(reg.writes, 2);
        assert!(quoted(Path::new(&"x".repeat(259))).is_err());
    }
}

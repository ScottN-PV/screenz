use crate::Result;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    time::Instant,
};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{HSTRING, PCWSTR, w},
};

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> Result<Self> {
        if h.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(h))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub(super) fn get(name: &str, max: usize) -> Result<Vec<u8>> {
    // Release builds always talk to GitHub over HTTPS. Only the isolated
    // Screenz Test build can use a loopback feed.
    #[cfg(not(feature = "setup-test"))]
    let (host, port, flags, policy, path) = (
        w!("github.com"),
        443,
        WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        format!("/ScottN-PV/screenz-releases/releases/latest/download/{name}"),
    );
    #[cfg(feature = "setup-test")]
    let (host, port, flags, policy, path) = (
        w!("127.0.0.1"),
        38167,
        WINHTTP_OPEN_REQUEST_FLAGS(0),
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        format!("/{name}"),
    );
    get_inner(host, port, flags, policy, &path, max)
}

#[cfg(test)]
pub(super) fn get_from_loopback(port: u16, name: &str, max: usize) -> Result<Vec<u8>> {
    get_inner(
        w!("127.0.0.1"),
        port,
        WINHTTP_OPEN_REQUEST_FLAGS(0),
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        &format!("/{name}"),
        max,
    )
}

fn get_inner(
    host: PCWSTR,
    port: u16,
    flags: WINHTTP_OPEN_REQUEST_FLAGS,
    policy: u32,
    path: &str,
    max: usize,
) -> Result<Vec<u8>> {
    if crate::policy::current().disable_update_check {
        return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
    }
    let start = Instant::now();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Screenz"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 15000)?;
        let server = Handle::new(WinHttpConnect(session.0, host, port, 0))?;
        let r = Handle::new(WinHttpOpenRequest(
            server.0,
            w!("GET"),
            &HSTRING::from(path),
            None,
            None,
            null(),
            flags,
        ))?;
        for (key, value) in [
            (WINHTTP_OPTION_REDIRECT_POLICY, policy),
            (
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
            ),
        ] {
            WinHttpSetOption(Some(r.0), key, Some(&value.to_ne_bytes()))?;
        }
        WinHttpSendRequest(r.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(r.0, null_mut())?;
        let mut status = 0u32;
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut status).cast()),
            &mut 4,
            null_mut(),
        )?;
        if status != 200 {
            return Err(format!("HTTP {status}").into());
        }
        // Grow on demand so a large advertised limit does not reserve memory up front.
        let mut out = Vec::with_capacity(max.min(64 * 1024));
        let mut buf = [0u8; 32768];
        loop {
            let mut count = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut count)?;
            if count == 0 {
                return Ok(out);
            }
            if out.len() + count as usize > max || start.elapsed().as_secs() > 120 {
                return Err("download exceeded limit".into());
            }
            out.extend_from_slice(&buf[..count as usize]);
        }
    }
}

//! Public downloads use the OS HTTPS stack on the existing updater worker.
//! No CLI, login, cookies, or repository-supplied URLs.
use super::{ACCESS, CANCELLED, INVALID, REPO, Result};
use std::{
    ffi::c_void,
    io::Write,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{Win32::Networking::WinHttp::*, core::w};

struct Handle(*mut c_void);
impl Handle {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            Err(ACCESS)
        } else {
            Ok(Self(raw))
        }
    }
    fn option(&self, name: u32, value: u32) -> Result<()> {
        // Synchronous request. WinHTTP consumes the DWORD before returning.
        check(unsafe { WinHttpSetOption(self.0, name, (&raw const value).cast(), 4) })
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn check(ok: i32) -> Result<()> {
    if ok != 0 { Ok(()) } else { Err(ACCESS) }
}

pub(super) fn api<W: Write>(
    asset: Option<u64>,
    limit: u64,
    mut output: W,
    cancelled: &dyn Fn() -> bool,
) -> Result<W> {
    if cancelled() {
        return Err(CANCELLED);
    }
    let deadline = Instant::now() + Duration::from_secs(if asset.is_some() { 180 } else { 30 });
    let path = match asset {
        Some(id) => format!("/{REPO}/assets/{id}"),
        None => format!("/{REPO}/latest"),
    };
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let accept = if asset.is_some() {
        w!("Accept: application/octet-stream\r\n")
    } else {
        w!("Accept: application/vnd.github+json\r\n")
    };
    // All handles stay on this worker and close in reverse order. No async
    // callbacks or retained output buffers. Keep Windows certificate checks.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("synxclip-updater"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(session.0, 4000, 5000, 5000, 8000))?;
        let connection = Handle::new(WinHttpConnect(session.0, w!("api.github.com"), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        request.option(
            WINHTTP_OPTION_REDIRECT_POLICY,
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        )?;
        request.option(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
        )?;
        check(WinHttpSendRequest(
            request.0,
            accept,
            u32::MAX,
            null(),
            0,
            0,
            0,
        ))?;
        check(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0u32;
        let mut size = 4u32;
        check(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut size,
            null_mut(),
        ))?;
        match status {
            200 => (),
            403 | 429 => return Err("GitHub limited update requests. Try again later."),
            _ => return Err(ACCESS),
        }
        let mut total = 0u64;
        let mut buffer = [0u8; 65536];
        loop {
            if cancelled() {
                return Err(CANCELLED);
            }
            if Instant::now() >= deadline {
                return Err("GitHub timed out. Try again later.");
            }
            let mut n = 0u32;
            check(WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut n,
            ))?;
            if n == 0 {
                break;
            }
            total += u64::from(n);
            if total > limit {
                return Err(INVALID);
            }
            output
                .write_all(&buffer[..n as usize])
                .map_err(|_| "Could not write the update. Check free disk space.")?;
        }
        if asset.is_some() && total != limit {
            return Err(INVALID);
        }
    }
    Ok(output)
}

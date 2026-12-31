//! Public downloads use the OS HTTPS stack on the existing updater worker.
//! No CLI, login, cookies, or repository-supplied URLs.
use super::{ACCESS, CANCELLED, INVALID, REPO, Result};
use std::{
    ffi::c_void,
    io::Write,
    ptr::{null, null_mut},
    sync::{Mutex, mpsc},
    thread,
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

static RETRY: Mutex<Option<Instant>> = Mutex::new(None);
const LIMITED: &str = "GitHub limited update requests. Try again later.";

pub(super) fn cooldown() -> Option<Duration> {
    RETRY
        .lock()
        .unwrap()
        .and_then(|until| until.checked_duration_since(Instant::now()))
}
fn seconds(retry: Option<u64>, reset: Option<u64>, now: u64, jitter: u64) -> Duration {
    let wait = retry
        .or_else(|| reset.and_then(|r| r.checked_sub(now)))
        .unwrap_or(3600);
    Duration::from_secs(wait.clamp(1, 86400) + 1 + jitter % 60)
}
fn header(request: &Handle, name: *const u16) -> Option<u64> {
    let mut buffer = [0u16; 32];
    let mut size = 64;
    check(unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CUSTOM,
            name,
            buffer.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
        )
    })
    .ok()?;
    String::from_utf16(buffer.get(..size as usize / 2)?)
        .ok()?
        .trim_end_matches(char::from(0))
        .parse()
        .ok()
}

// Synchronous WinHTTP can block in DNS or a read. Only the short-lived network
// thread owns those handles. It never owns a staged file or the install step.
enum Chunk {
    Data(Vec<u8>),
    Done(Result<()>),
}
fn drain<W: Write>(
    rx: mpsc::Receiver<Chunk>,
    mut output: W,
    cancelled: &dyn Fn() -> bool,
) -> Result<W> {
    loop {
        if cancelled() {
            return Err(CANCELLED);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Chunk::Done(result)) => return result.map(|()| output),
            Ok(Chunk::Data(bytes)) => output
                .write_all(&bytes)
                .map_err(|_| "Could not write the update. Check free disk space.")?,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ACCESS),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}

pub(super) fn api<W: Write>(
    asset: Option<u64>,
    limit: u64,
    output: W,
    cancelled: &dyn Fn() -> bool,
) -> Result<W> {
    if cancelled() {
        return Err(CANCELLED);
    }
    if cooldown().is_some() {
        return Err(LIMITED);
    }
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = download(asset, limit, &tx);
        let _ = tx.send(Chunk::Done(result));
    });
    drain(rx, output, cancelled)
}

fn download(asset: Option<u64>, limit: u64, tx: &mpsc::SyncSender<Chunk>) -> Result<()> {
    // A stalled connection ends after 8 seconds without data, set below. The
    // total only needs to stop an endless download on a slow one.
    let deadline = Instant::now() + Duration::from_secs(if asset.is_some() { 1800 } else { 30 });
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
            403 | 429 => {
                let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
                let reset = if header(&request, w!("X-RateLimit-Remaining")) == Some(0) {
                    header(&request, w!("X-RateLimit-Reset"))
                } else {
                    None
                };
                let delay = seconds(
                    header(&request, w!("Retry-After")),
                    reset,
                    now.as_secs(),
                    now.subsec_nanos() as u64,
                );
                *RETRY.lock().unwrap() = Some(Instant::now() + delay);
                return Err(LIMITED);
            }
            _ => return Err(ACCESS),
        }
        let mut total = 0u64;
        let mut buffer = [0u8; 65536];
        loop {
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
            tx.send(Chunk::Data(buffer[..n as usize].to_vec()))
                .map_err(|_| CANCELLED)?;
        }
        if asset.is_some() && total != limit {
            return Err(INVALID);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_limit_uses_server_delay_with_jitter() {
        assert_eq!(seconds(Some(42), Some(200), 100, 1).as_secs(), 44);
        assert_eq!(seconds(None, Some(200), 100, 5).as_secs(), 106);
        assert_eq!(seconds(None, None, 100, 60).as_secs(), 3601);
    }
    #[test]
    fn cancellation_drops_blocked_stream() {
        let (tx, rx) = mpsc::sync_channel(1);
        let start = Instant::now();
        assert_eq!(
            drain(rx, Vec::new(), &|| start.elapsed()
                >= Duration::from_millis(50))
            .unwrap_err(),
            CANCELLED
        );
        assert!(tx.send(Chunk::Data(vec![])).is_err());
    }
}

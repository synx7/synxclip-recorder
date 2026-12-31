use crate::engine::Command;
use std::os::windows::ffi::OsStrExt;
use synxclip::settings::Shortcut;
unsafe extern "C" {
    fn clip_capture_info(build: *mut u32, template: *mut u32, instance: *mut u32);
    fn clip_cover(path: *const u16, rgba: *mut u8) -> bool;
    fn clip_audio_sessions(pids: *mut u32, playing: *mut bool, limit: usize) -> usize;
    fn clip_microphone(out: *mut u16, n: usize);
    fn clip_recycle(path: *const u16) -> bool;
    fn clip_feedback(sound: bool, notify: bool, saved: bool);
}
pub fn capture_details(error: &str, mode: &str) -> (String, String) {
    let (mut build, mut template, mut instance) = (0, u32::MAX, u32::MAX);
    unsafe {
        clip_capture_info(&mut build, &mut template, &mut instance);
    }
    capture_report(error, mode, build, template, instance)
}
fn capture_report(
    error: &str,
    mode: &str,
    build: u32,
    template: u32,
    instance: u32,
) -> (String, String) {
    fn label(v: u32) -> &'static str {
        match v {
            4 => "disabled",
            3 => "manual",
            2 => "automatic",
            _ => "unknown",
        }
    }
    let summary = if error.contains("0x80070422") || error.contains("0x80070426") {
        if template == 4 || instance == 4 {
            "Windows CaptureService is disabled. Check its startup setting."
        } else {
            "A Windows service is unavailable. Check capture settings."
        }
    } else if error.contains("0x80070005") {
        "Windows denied access. Check screen capture permissions."
    } else if error.contains("0x800704C7") {
        "Windows capture was cancelled."
    } else if error.contains("checking Windows Graphics Capture support") {
        "Windows Graphics Capture is unavailable."
    } else if error.contains("encoder") || error.contains("H.264") {
        "Hardware encoding failed. Check your graphics driver."
    } else {
        "Windows capture failed."
    };
    let code = error
        .split_once("(0x")
        .and_then(|(_, s)| s.get(..8))
        .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()));
    let summary = code.map_or_else(|| summary.to_owned(), |c| format!("{summary} (0x{c})"));
    let details = format!(
        "synxclip {} | Windows build {build} | {mode}\n{error}\nCaptureService template {} | user instance {}",
        env!("CARGO_PKG_VERSION"),
        label(template),
        label(instance)
    );
    (summary, details)
}
#[test]
fn diagnostic_requires_evidence_before_naming_disabled_service() {
    let e = "Video error while creating primary monitor capture item (0x80070422)";
    let (text, details) = capture_report(e, "desktop", 26100, 3, u32::MAX);
    assert!(!text.contains("disabled") && details.contains(e) && details.contains("26100"));
    assert!(
        capture_report(e, "desktop", 26100, 3, 4)
            .0
            .contains("disabled")
    );
    for (error, hint) in [
        ("0x80070005", "permissions"),
        ("0x800704C7", "cancelled"),
        ("checking Windows Graphics Capture support", "unavailable"),
        ("H.264 encoder", "driver"),
    ] {
        assert!(capture_report(error, "game", 0, 3, 3).0.contains(hint));
    }
}
fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}
pub fn cover(path: &Path) -> Option<rune::Pixels> {
    let mut bytes = vec![0; 320 * 180 * 4];
    // WIC writes exactly one 320x180 RGBA image before returning success.
    unsafe { clip_cover(wide(path).as_ptr(), bytes.as_mut_ptr()) }
        .then(|| rune::Pixels::from_rgba(320, 180, bytes))
}
// Same-directory publication without replacing an existing name. This also
// works on removable filesystems that do not support NTFS hard links.
pub fn publish(src: &Path, dst: &Path) -> std::io::Result<()> {
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileW(wide(src).as_ptr(), wide(dst).as_ptr())
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
pub fn recycle(p: &Path) -> bool {
    unsafe { clip_recycle(wide(p).as_ptr()) }
}
pub fn feedback(sound: bool, notify: bool) {
    if sound || notify {
        thread::spawn(move || unsafe { clip_feedback(sound, notify, true) });
    }
}
/// A lost clip is always reported. The player may be in a full screen game.
pub fn save_failed() {
    thread::spawn(|| unsafe { clip_feedback(true, true, false) });
}
pub fn microphone() -> String {
    let mut name = [0u16; 512];
    unsafe { clip_microphone(name.as_mut_ptr(), name.len()) }
    let n = name.iter().position(|v| *v == 0).unwrap_or(name.len());
    if n == 0 {
        return "Default microphone".into();
    }
    let label = String::from_utf16_lossy(&name[..n]);
    label
        .split_once('(')
        .map(|(_, x)| x.trim_end_matches(')'))
        .unwrap_or(&label)
        .chars()
        .take(50)
        .collect()
}
/// Apps with an audio session on the default output, and whether they play now.
pub fn audio_apps() -> Vec<(PathBuf, bool)> {
    let (mut pids, mut playing) = ([0; 256], [false; 256]);
    let n = unsafe { clip_audio_sessions(pids.as_mut_ptr(), playing.as_mut_ptr(), pids.len()) };
    pids.into_iter()
        .zip(playing)
        .take(n)
        .filter_map(|(pid, playing)| Some((process_path(pid)?, playing)))
        .collect()
}
/// Replaces the device at the start of a path with its drive letter.
pub fn drive_path(path: &str) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    ('A'..='Z').find_map(|letter| {
        let mut device = [0u16; 256];
        let drive = [letter as u16, ':' as u16, 0];
        if unsafe { QueryDosDeviceW(drive.as_ptr(), device.as_mut_ptr(), 256) } == 0 {
            return None;
        }
        let end = device.iter().position(|c| *c == 0)?;
        let rest = path.strip_prefix(&String::from_utf16_lossy(&device[..end]))?;
        rest.starts_with('\\')
            .then(|| format!("{letter}:{rest}").into())
    })
}
/// The product name that Windows shows for an executable.
pub fn app_name(exe: &Path) -> Option<String> {
    use windows_sys::Win32::UI::Shell::*;
    let mut name = [0u16; 128];
    let mut n = name.len() as u32;
    let found = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_BYEXENAME,
            ASSOCSTR_FRIENDLYAPPNAME,
            wide(exe).as_ptr(),
            std::ptr::null(),
            name.as_mut_ptr(),
            &mut n,
        )
    } == 0;
    let name = String::from_utf16_lossy(&name[..(n as usize).saturating_sub(1).min(127)]);
    let name = name.trim();
    (found && !name.is_empty()).then(|| name.into())
}
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let mut total = 0;
    let mut free = 0;
    let directory = path.ancestors().find(|f| f.is_dir())?;
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide(directory).as_ptr(),
            &mut free,
            &mut total,
            null_mut(),
        )
    };
    (ok != 0 && total > 0).then_some((free, total))
}
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::mpsc,
    thread,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND},
    System::Threading::*,
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn executable(hwnd: HWND) -> Option<PathBuf> {
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 {
        return None;
    }
    process_path(pid)
}
/// None for this process and for processes that Windows protects.
fn process_path(pid: u32) -> Option<PathBuf> {
    if pid == std::process::id() {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 2048];
        let mut n = path.len() as u32;
        let found = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut n);
        CloseHandle(process);
        (found != 0).then(|| PathBuf::from(OsString::from_wide(&path[..n as usize])))
    }
}
struct Search<'a> {
    filter: Option<&'a synxclip::settings::Settings>,
    results: Vec<(usize, PathBuf)>,
}
/// Some games open a helper window of a few pixels before the real one.
fn tiny(hwnd: HWND) -> bool {
    let mut area = Default::default();
    let known = unsafe { GetWindowRect(hwnd, &mut area) } != 0;
    known && (area.right - area.left < 64 || area.bottom - area.top < 64)
}
unsafe extern "system" fn collect(hwnd: HWND, data: isize) -> i32 {
    unsafe {
        if IsWindowVisible(hwnd) != 0
            && IsIconic(hwnd) == 0
            && GetWindowTextLengthW(hwnd) > 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            && !tiny(hwnd)
            && let Some(path) = executable(hwnd)
        {
            // EnumWindows calls synchronously, with the Search borrowed by windows().
            let search = &mut *(data as *mut Search<'_>);
            if let Some(cfg) = search.filter {
                if cfg.records(&path) {
                    search.results.push((hwnd as usize, path));
                    return 0;
                }
            } else {
                search.results.push((hwnd as usize, path));
            }
        }
    }
    1
}
fn windows(filter: Option<&synxclip::settings::Settings>) -> Vec<(usize, PathBuf)> {
    let mut list = Search {
        filter,
        results: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(collect), &mut list as *mut _ as isize);
    }
    list.results
}
pub fn choices() -> Vec<PathBuf> {
    let mut paths: Vec<_> = windows(None).into_iter().map(|(_, path)| path).collect();
    paths.sort();
    paths.dedup();
    paths
}
pub fn find(cfg: &synxclip::settings::Settings) -> Option<(usize, PathBuf)> {
    // EnumWindows returns windows in Z order. Keep the current session until it
    // closes, even if a different allowed game comes to the foreground.
    windows(Some(cfg)).into_iter().next()
}
/// Whether another window hides all of this app's main window.
pub fn covered() -> bool {
    use windows_sys::Win32::{Foundation::RECT, Graphics::Dwm::*, Graphics::Gdi::*};
    struct Order {
        above: Vec<RECT>,
        covered: bool,
    }
    // Windows arrive from front to back. Stop at our own.
    unsafe extern "system" fn next(hwnd: HWND, data: isize) -> i32 {
        unsafe {
            let order = &mut *(data as *mut Order);
            let (mut area, mut pid, mut cloaked) = (RECT::default(), 0, 0u32);
            if IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || GetWindowRect(hwnd, &mut area) == 0
            {
                return 1;
            }
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() {
                if area.right - area.left < 600 {
                    return 1; // A menu or tooltip.
                }
                // A maximized window extends past the edges of its monitor.
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                GetMonitorInfoW(
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                );
                let m = monitor.rcMonitor;
                order.covered = order.above.iter().any(|a| {
                    a.left <= area.left.max(m.left)
                        && a.top <= area.top.max(m.top)
                        && a.right >= area.right.min(m.right)
                        && a.bottom >= area.bottom.min(m.bottom)
                });
                return 0;
            }
            // Overlays let this window show through. Cloaked windows are on
            // another virtual desktop or suspended.
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if style & (WS_EX_LAYERED | WS_EX_TRANSPARENT) == 0
                && (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4)
                    != 0
                    || cloaked == 0)
            {
                order.above.push(area);
            }
            1
        }
    }
    let mut order = Order {
        above: Vec::new(),
        covered: false,
    };
    unsafe {
        EnumWindows(Some(next), &mut order as *mut _ as isize);
    }
    order.covered
}
/// The foreground app, when its window covers a whole monitor. A maximized
/// window with a title bar does not count, even where there is no taskbar.
pub fn fullscreen_app() -> Option<PathBuf> {
    covering_app(unsafe { GetForegroundWindow() } as usize)
}
pub fn covering_app(hwnd: usize) -> Option<PathBuf> {
    use windows_sys::Win32::Graphics::Gdi::*;
    let hwnd = hwnd as HWND;
    unsafe {
        let mut window = Default::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if hwnd.is_null()
            || GetWindowRect(hwnd, &mut window) == 0
            || GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            ) == 0
        {
            return None;
        }
        let screen = monitor.rcMonitor;
        let caption = GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION;
        if (caption && IsZoomed(hwnd) != 0)
            || window.left > screen.left
            || window.top > screen.top
            || window.right < screen.right
            || window.bottom < screen.bottom
        {
            return None;
        }
        executable(hwnd)
    }
}
pub use synxclip::settings::same_game as same_path;
pub fn minimized(hwnd: usize) -> bool {
    hwnd != 0 && hwnd != usize::MAX && unsafe { IsIconic(hwnd as HWND) != 0 }
}
pub fn still_target(hwnd: usize, game: &Path) -> bool {
    if unsafe { IsWindow(hwnd as HWND) == 0 } {
        return false;
    }
    // A transient PROCESS_QUERY_LIMITED_INFORMATION failure should not throw
    // away a perfectly good replay. The next check still validates the path.
    executable(hwnd as HWND).is_none_or(|p| same_path(&p, game))
}

thread_local! {static TX: std::cell::OnceCell<mpsc::Sender<Command>>=const{std::cell::OnceCell::new()};}
unsafe extern "system" fn foreground(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    TX.with(|slot| {
        if let Some(tx) = slot.get() {
            let _ = tx.send(Command::Foreground);
        }
    });
}
mod single_key;
const CAPTURE_TARGET: u32 = WM_APP + 1;
const BINDING_HEARTBEAT: usize = 1;
pub struct Listener(u32, Option<thread::JoinHandle<()>>, Option<usize>);
impl Listener {
    pub fn capture_target(&mut self, hwnd: usize) {
        if let Some(target) = &mut self.2
            && *target != hwnd
            && unsafe { PostThreadMessageW(self.0, CAPTURE_TARGET, hwnd, 0) } != 0
        {
            *target = hwnd;
        }
    }
    #[cfg(test)]
    pub fn test_hotkey(&self) {
        // Exercise only our private message queue, never send a real key to the desktop.
        unsafe {
            assert_ne!(PostThreadMessageW(self.0, WM_HOTKEY, 1, 0), 0);
        }
    }
    pub fn spawn(tx: mpsc::Sender<Command>, keys: [Shortcut; 2]) -> Self {
        let (ready, id) = mpsc::sync_channel(1);
        let join = thread::spawn(move || unsafe {
            let _ = TX.with(|slot| slot.set(tx.clone()));
            let mut msg = MSG::default();
            PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
            let hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            let mut active = [String::new(), String::new()];
            for (i, key) in keys.into_iter().enumerate() {
                if key.passthrough()
                    || RegisterHotKey(null_mut(), i as i32 + 1, key.mods | MOD_NOREPEAT, key.vk)
                        != 0
                {
                    active[i] = key.label();
                }
            }
            if active[0].is_empty()
                && keys[0] == (Shortcut { mods: 1, vk: 121 })
                && RegisterHotKey(
                    null_mut(),
                    1,
                    MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    VK_F10 as u32,
                ) != 0
            {
                active[0] = "Ctrl Shift F10".into();
            }
            let _ = tx.send(Command::Keys(active.clone(), !hook.is_null()));
            let _ = ready.send(GetCurrentThreadId());
            // Another program can hold a shortcut at sign-in and release it later.
            let mut retry = 0;
            if active.iter().any(String::is_empty) {
                retry = SetTimer(null_mut(), 0, 15_000, None);
            }
            let mut single: Option<single_key::Binding> = None;
            let mut heartbeat = 0;
            let mut target = 0;
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                // A thread timer with no HWND gets a system-assigned ID.
                let changed = msg.message == CAPTURE_TARGET && keys[0].passthrough();
                if changed || (heartbeat != 0 && msg.message == WM_TIMER && msg.wParam == heartbeat)
                {
                    if changed {
                        target = msg.wParam;
                        single.take();
                        if heartbeat != 0 {
                            KillTimer(null_mut(), heartbeat);
                            heartbeat = 0;
                        }
                        if target != 0 {
                            heartbeat = SetTimer(null_mut(), BINDING_HEARTBEAT, 500, None);
                        }
                    }
                    if target != 0 && single.is_none() {
                        single = single_key::Binding::new(keys[0].vk, target);
                    }
                    let ok =
                        target == 0 || single.as_mut().is_some_and(|b| b.ensure_registration());
                    if changed || ok == active[0].is_empty() {
                        active[0] = if ok { keys[0].label() } else { String::new() };
                        let _ = tx.send(Command::Keys(active.clone(), !hook.is_null()));
                    }
                } else if retry != 0 && msg.message == WM_TIMER && msg.wParam == retry {
                    let mut found = false;
                    let mut waiting = false;
                    for (i, key) in keys.into_iter().enumerate() {
                        if key.passthrough() || !active[i].is_empty() {
                            continue;
                        }
                        if RegisterHotKey(null_mut(), i as i32 + 1, key.mods | MOD_NOREPEAT, key.vk)
                            != 0
                        {
                            active[i] = key.label();
                            found = true;
                        } else {
                            waiting = true;
                        }
                    }
                    if found {
                        let _ = tx.send(Command::Keys(active.clone(), !hook.is_null()));
                    }
                    if !waiting {
                        KillTimer(null_mut(), retry);
                        retry = 0;
                    }
                } else if msg.message == WM_HOTKEY && msg.wParam == 1 && !keys[0].passthrough() {
                    let _ = tx.send(Command::Save);
                } else if msg.message == WM_HOTKEY && msg.wParam == 2 {
                    let _ = tx.send(Command::Toggle);
                } else {
                    if msg.message == WM_INPUT && single.as_mut().is_some_and(|s| s.pressed(&msg)) {
                        let _ = tx.send(Command::Save);
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            for timer in [heartbeat, retry] {
                if timer != 0 {
                    KillTimer(null_mut(), timer);
                }
            }
            for id in 1..=2 {
                UnregisterHotKey(null_mut(), id);
            }
            if !hook.is_null() {
                UnhookWinEvent(hook);
            }
        });
        Self(
            id.recv().unwrap(),
            Some(join),
            keys[0].passthrough().then_some(0),
        )
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.0, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

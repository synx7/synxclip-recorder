use crate::engine::Command;
use std::os::windows::ffi::OsStrExt;
use synxclip::settings::Shortcut;
unsafe extern "C" {
    fn clip_cover(path: *const u16, rgba: *mut u8) -> bool;
    fn clip_microphone(out: *mut u16, n: usize);
    fn clip_recycle(path: *const u16) -> bool;
    fn clip_feedback(sound: bool, notify: bool);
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
        thread::spawn(move || unsafe { clip_feedback(sound, notify) });
    }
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
    unsafe {
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == std::process::id() {
            return None;
        }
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
unsafe extern "system" fn collect(hwnd: HWND, data: isize) -> i32 {
    unsafe {
        if IsWindowVisible(hwnd) != 0
            && IsIconic(hwnd) == 0
            && GetWindowTextLengthW(hwnd) > 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            && let Some(path) = executable(hwnd)
        {
            // EnumWindows calls synchronously, with the Search borrowed by windows().
            let search = &mut *(data as *mut Search<'_>);
            if let Some(cfg) = search.filter {
                if cfg.enabled_games().any(|g| same_path(g, &path)) {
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
            let mut single: Option<single_key::Binding> = None;
            let heartbeat = SetTimer(null_mut(), BINDING_HEARTBEAT, 500, None);
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.message == WM_TIMER && msg.wParam == BINDING_HEARTBEAT {
                    if let Some(binding) = single.as_ref() {
                        binding.ensure_registration();
                    }
                } else if msg.message == CAPTURE_TARGET && keys[0].passthrough() {
                    single.take();
                    if msg.wParam != 0 {
                        single = single_key::Binding::new(keys[0].vk, msg.wParam);
                    }
                    active[0] = if msg.wParam == 0 || single.is_some() {
                        keys[0].label()
                    } else {
                        String::new()
                    };
                    let _ = tx.send(Command::Keys(active.clone(), !hook.is_null()));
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
            if heartbeat != 0 {
                KillTimer(null_mut(), heartbeat);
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

//! Pass a single ordinary save key through to the game. A global hotkey would
//! consume it in every Windows application, even when replay is idle.
use super::*;
use windows_sys::Win32::UI::Input::*;

pub(super) struct Binding {
    window: HWND,
    previous: Option<RAWINPUTDEVICE>,
    target: usize,
    vk: u32,
    held: bool,
}

// Raw input has one keyboard target per process. Preserve the UI's registration
// while the save listener temporarily takes over during replay.
fn registered_keyboard() -> Option<RAWINPUTDEVICE> {
    let mut count = 0;
    let size = size_of::<RAWINPUTDEVICE>() as u32;
    unsafe {
        if GetRegisteredRawInputDevices(null_mut(), &mut count, size) != 0 || count == 0 {
            return None;
        }
        let mut devices = vec![RAWINPUTDEVICE::default(); count as usize];
        let n = GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut count, size);
        if n == u32::MAX {
            return None;
        }
        devices
            .into_iter()
            .take(n as usize)
            .find(|d| d.usUsagePage == 1 && d.usUsage == 6)
    }
}

fn keyboard(window: HWND) -> RAWINPUTDEVICE {
    RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: if window.is_null() {
            RIDEV_REMOVE
        } else {
            RIDEV_INPUTSINK
        },
        hwndTarget: window,
    }
}

fn register(device: RAWINPUTDEVICE) -> bool {
    unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

impl Binding {
    pub(super) fn new(vk: u32, target: usize) -> Option<Self> {
        // Message-only window on the existing hotkey thread. No hooks or polling.
        unsafe {
            let window = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null_mut(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if window.is_null() {
                return None;
            }
            let previous = registered_keyboard();
            if !register(keyboard(window)) {
                DestroyWindow(window);
                return None;
            }
            Some(Self {
                window,
                previous,
                target,
                vk,
                held: GetAsyncKeyState(vk as i32) < 0,
            })
        }
    }

    pub(super) fn pressed(&mut self, msg: &MSG) -> bool {
        if msg.hwnd != self.window {
            return false;
        }
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        unsafe {
            let bytes = GetRawInputData(
                msg.lParam as HRAWINPUT,
                RID_INPUT,
                (&mut input as *mut RAWINPUT).cast(),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            );
            if bytes == u32::MAX
                || bytes < (size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()) as u32
                || input.header.dwType != RIM_TYPEKEYBOARD
            {
                return false;
            }
            let key = input.data.keyboard;
            if !self.edge(
                u32::from(key.VKey),
                u32::from(key.Flags) & RI_KEY_BREAK == 0,
            ) {
                return false;
            }
            let focus = GetForegroundWindow();
            let mut pid = 0;
            if focus.is_null() || GetWindowThreadProcessId(focus, &mut pid) == 0 {
                return false;
            }
            let modified = [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                .iter()
                .any(|k| GetAsyncKeyState(i32::from(*k)) < 0);
            self.allowed(focus as usize, pid, modified)
        }
    }

    pub(super) fn ensure_registration(&mut self) -> bool {
        // Rune and some overlays legitimately replace the process-wide raw
        // keyboard registration. Reclaim it on the listener thread so a saved
        // ordinary key cannot silently stop working after startup.
        if registered_keyboard().is_none_or(|d| d.hwndTarget != self.window) {
            self.held = unsafe { GetAsyncKeyState(self.vk as i32) < 0 };
            return register(keyboard(self.window));
        }
        // The key can be released on the lock screen, where no input arrives.
        self.held &= unsafe { GetAsyncKeyState(self.vk as i32) < 0 };
        true
    }

    fn edge(&mut self, vk: u32, down: bool) -> bool {
        if vk != self.vk {
            return false;
        }
        let was_held = std::mem::replace(&mut self.held, down);
        down && !was_held
    }

    fn allowed(&self, focus: usize, pid: u32, modified: bool) -> bool {
        !modified
            && pid != std::process::id()
            && (self.target == usize::MAX || self.target == focus)
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if registered_keyboard().is_some_and(|d| d.hwndTarget == self.window)
            && !self.previous.is_some_and(register)
        {
            register(keyboard(null_mut()));
        }
        unsafe {
            DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_keys_are_nonexclusive_and_fire_once_in_the_selected_game() {
        for vk in [65, 83, 68, 187, 189, 107, 109] {
            let previous = registered_keyboard().map(|d| d.hwndTarget);
            let mut binding = Binding::new(vk, 123).expect("register keyboard input");
            let device = registered_keyboard().unwrap();
            assert_eq!(device.hwndTarget, binding.window);
            assert_eq!(device.dwFlags, RIDEV_INPUTSINK);
            assert!(register(keyboard(null_mut())));
            assert!(binding.ensure_registration());
            assert_eq!(registered_keyboard().unwrap().hwndTarget, binding.window);
            binding.edge(vk, false);
            assert!(!binding.edge(32, true));
            assert!(binding.edge(vk, true));
            assert!(!binding.edge(vk, true));
            assert!(!binding.edge(vk, false));
            assert!(binding.edge(vk, true));
            assert!(binding.allowed(123, 0, false));
            assert!(!binding.allowed(124, 0, false));
            assert!(!binding.allowed(123, 0, true));
            assert!(!binding.allowed(123, std::process::id(), false));
            binding.target = usize::MAX;
            assert!(binding.allowed(124, 0, false));
            assert!(!binding.allowed(124, std::process::id(), false));
            drop(binding);
            assert_eq!(registered_keyboard().map(|d| d.hwndTarget), previous);
        }
    }
}

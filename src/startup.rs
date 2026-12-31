//! Register once per Windows user. No machine-wide changes or administrator rights.
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

struct Startup {
    run: PCWSTR,
    preferences: PCWSTR,
}
const USER: Startup = Startup {
    run: w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
    preferences: w!(r"Software\synxclip"),
};
const APP: PCWSTR = w!("synxclip");
const CONFIGURED: PCWSTR = w!("StartupConfigured");

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
pub(crate) fn read(key: PCWSTR, name: PCWSTR) -> io::Result<Option<OsString>> {
    let mut buffer = vec![0u16; 32768];
    let mut bytes = (buffer.len() * 2) as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(code)?;
    let len = buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len());
    Ok(Some(OsString::from_wide(&buffer[..len])))
}
/// The text value `name` of each key directly below `key`.
pub(crate) fn read_children(key: PCWSTR, name: PCWSTR) -> Vec<String> {
    let mut found = Vec::new();
    let mut root = null_mut();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, key, 0, KEY_READ, &mut root) != ERROR_SUCCESS {
            return found;
        }
        for index in 0.. {
            let mut child = [0u16; 256];
            let mut len = child.len() as u32;
            if RegEnumKeyExW(
                root,
                index,
                child.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                null_mut(),
                null_mut(),
                null_mut(),
            ) != ERROR_SUCCESS
            {
                break;
            }
            let mut value = [0u16; 2048];
            let mut bytes = size_of_val(&value) as u32;
            if RegGetValueW(
                root,
                child.as_ptr(),
                name,
                RRF_RT_REG_SZ,
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            ) == ERROR_SUCCESS
            {
                let len = value.iter().position(|c| *c == 0).unwrap_or(value.len());
                found.push(String::from_utf16_lossy(&value[..len]));
            }
        }
        RegCloseKey(root);
    }
    found
}
pub(crate) fn write(key: PCWSTR, name: PCWSTR, value: &std::ffi::OsStr) -> io::Result<()> {
    let data: Vec<_> = value.encode_wide().chain([0]).collect();
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    })
}

impl Startup {
    fn target(&self) -> io::Result<Option<PathBuf>> {
        Ok(read(self.run, APP)?.map(|s| {
            let mut path: Vec<_> = s.encode_wide().collect();
            if let Some(bare) =
                path.strip_suffix(&" --startup".encode_utf16().collect::<Vec<_>>()[..])
            {
                path.truncate(bare.len());
            }
            if path.len() >= 2 && path.first() == Some(&34) && path.last() == Some(&34) {
                path.pop();
                path.remove(0);
            }
            PathBuf::from(OsString::from_wide(&path))
        }))
    }
    fn register(&self, exe: &Path) -> io::Result<()> {
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" --startup");
        write(self.run, APP, &command)
    }
    fn configure(&self, exe: &Path, choice: Option<bool>) -> io::Result<()> {
        let first = read(self.preferences, CONFIGURED)?.is_none();
        let target = self.target()?;
        // A missing entry after initialization is an opt-out. Only repair
        // a moved executable while the entry still exists.
        let moved = target
            .as_ref()
            .is_some_and(|p| p != exe && matches!(p.try_exists(), Ok(false)));
        match choice {
            Some(false) if target.is_some() => {
                check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, self.run, APP) })?
            }
            Some(true) => self.register(exe)?,
            None if (first && target.is_none()) || moved => self.register(exe)?,
            // Upgrade v0.1.4 only when this EXE owns the working registration.
            None if target.as_deref() == Some(exe)
                && read(self.run, APP)?
                    .is_some_and(|s| !s.to_string_lossy().ends_with(" --startup")) =>
            {
                self.register(exe)?;
            }
            _ => {}
        }
        if first {
            write(self.preferences, CONFIGURED, "1".as_ref())?;
        }
        Ok(())
    }
}
pub fn configured() -> bool {
    !matches!(read(USER.preferences, CONFIGURED), Ok(None))
}
pub fn relocate(exe: &Path, uninstall: bool) -> io::Result<()> {
    if let Some(target) = USER.target()? {
        if uninstall {
            if synxclip::settings::same_game(&target, exe) {
                USER.configure(exe, Some(false))?;
            }
        } else if target != exe {
            USER.register(exe)?;
        }
    }
    Ok(())
}
pub fn initialize() -> io::Result<()> {
    USER.configure(&std::env::current_exe()?, None)
}
pub fn enabled() -> io::Result<bool> {
    Ok(USER.target()?.is_some_and(|path| path.is_file()))
}
pub fn set(enable: bool) -> io::Result<bool> {
    USER.configure(&std::env::current_exe()?, Some(enable))?;
    enabled()
}

#[test]
fn first_run_move_second_copy_and_opt_out() -> io::Result<()> {
    // All values are isolated in a temporary key, never the Windows Run key.
    let key: Vec<u16> = format!(
        r"Software\synxclip-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
    .encode_utf16()
    .chain([0])
    .collect();
    let test = Startup {
        run: key.as_ptr(),
        preferences: key.as_ptr(),
    };
    let exe = std::env::current_exe()?;
    let old = exe.with_file_name("nonexistent old location.exe");
    test.configure(&old, None)?;
    assert_eq!(test.target()?.as_ref(), Some(&old));
    assert!(
        read(test.run, APP)?
            .unwrap()
            .to_string_lossy()
            .starts_with('"')
    );
    test.configure(&exe, None)?;
    assert_eq!(test.target()?.as_ref(), Some(&exe));
    write(test.run, APP, format!("\"{}\"", exe.display()).as_ref())?;
    test.configure(&exe, None)?;
    assert!(
        read(test.run, APP)?
            .unwrap()
            .to_string_lossy()
            .ends_with("\" --startup")
    );
    test.configure(&old, None)?;
    assert_eq!(test.target()?.as_ref(), Some(&exe));
    test.configure(&exe, Some(false))?;
    test.configure(&exe, None)?;
    assert!(test.target()?.is_none());
    test.configure(&exe, Some(true))?;
    assert_eq!(test.target()?.as_ref(), Some(&exe));
    check(unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key.as_ptr()) })
}

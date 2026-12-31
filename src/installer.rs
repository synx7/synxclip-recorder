//! Per-user install. The release executable doubles as the setup bootstrapper.
use crate::{startup, updates::install};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
};
use synxclip::settings::{root, same_game};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
        UI::{
            Shell::{CSIDL_FLAG_CREATE, CSIDL_PROGRAMS, SHGetFolderPathW},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
const KEY: *const u16 = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\synxclip");
const VERSION: &str = env!("CARGO_PKG_VERSION");
unsafe extern "C" {
    fn synx_shortcut(exe: *const u16, link: *const u16) -> bool;
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}
fn message(body: &str, flags: u32) -> i32 {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(OsStr::new(body)).as_ptr(),
            w!("synxclip"),
            flags,
        )
    }
}
fn target() -> PathBuf {
    root()
        .parent()
        .unwrap()
        .join("Programs/synxclip/synxclip.exe")
}
fn shortcut() -> io::Result<PathBuf> {
    let mut path = [0; 260];
    if unsafe {
        SHGetFolderPathW(
            null_mut(),
            (CSIDL_PROGRAMS | CSIDL_FLAG_CREATE) as i32,
            null_mut(),
            0,
            path.as_mut_ptr(),
        )
    } != 0
    {
        return Err(io::Error::other("Cannot locate Start menu"));
    }
    let n = path.iter().position(|&x| x == 0).unwrap_or(path.len());
    Ok(PathBuf::from(OsString::from_wide(&path[..n])).join("synxclip.lnk"))
}
fn is_setup(exe: &Path) -> bool {
    let name = exe
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let stem = name
        .split_once(" (")
        .filter(|(_, suffix)| {
            suffix
                .strip_suffix(')')
                .is_some_and(|x| x.parse::<u32>().is_ok())
        })
        .map_or(name.as_str(), |(stem, _)| stem);
    matches!(stem, "synxclip setup" | "synxclip-setup" | "synxclip.setup")
}
fn register(exe: &Path, link: &Path, key: *const u16, repair: bool) -> io::Result<()> {
    if !repair
        && link.is_file()
        && startup::read(key, w!("DisplayVersion"))?.as_deref() == Some(OsStr::new(VERSION))
    {
        return Ok(());
    }
    fs::create_dir_all(link.parent().unwrap())?;
    if !unsafe {
        synx_shortcut(
            wide(exe.as_os_str()).as_ptr(),
            wide(link.as_os_str()).as_ptr(),
        )
    } {
        return Err(io::Error::other("Cannot create Start menu shortcut"));
    }
    let mut uninstall = OsString::from("\"");
    uninstall.push(exe);
    uninstall.push("\" --uninstall");
    startup::write(key, w!("DisplayName"), OsStr::new("synxclip"))?;
    startup::write(key, w!("Publisher"), OsStr::new("synx7"))?;
    startup::write(
        key,
        w!("InstallLocation"),
        exe.parent().unwrap().as_os_str(),
    )?;
    startup::write(key, w!("DisplayIcon"), exe.as_os_str())?;
    startup::write(key, w!("UninstallString"), &uninstall)?;
    startup::write(key, w!("DisplayVersion"), OsStr::new(VERSION))
}
fn place(source: &Path, dest: &Path, backup: &Path) -> io::Result<()> {
    let ver =
        install::identity(source).ok_or_else(|| io::Error::other("Invalid setup executable"))?;
    let old = if dest.try_exists()? {
        let old = install::identity(dest)
            .ok_or_else(|| io::Error::other("Another file occupies the installation path"))?;
        if old > ver {
            return Err(io::Error::other(
                "A newer synxclip version is already installed.",
            ));
        }
        if old == ver && install::digest(source)? == install::digest(dest)? {
            return Ok(());
        }
        Some(old)
    } else {
        None
    };
    fs::create_dir_all(dest.parent().unwrap())?;
    let hash = install::digest(source)?;
    let (stage, mut f) = install::Stage::new(dest).map_err(io::Error::other)?;
    io::copy(&mut fs::File::open(source)?, &mut f)?;
    f.sync_all()?;
    drop(f);
    stage.verify(ver, &hash).map_err(io::Error::other)?;
    if let Some(old) = old {
        fs::create_dir_all(backup)?;
        let peer = install::matching_copy(dest);
        stage
            .install(dest, old, backup, peer.as_deref(), &hash)
            .map_err(io::Error::other)?;
    } else {
        stage.publish_new(dest).map_err(io::Error::other)?;
    }
    Ok(())
}
fn unregister(link: &Path, key: *const u16) -> io::Result<()> {
    match fs::remove_file(link) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let result = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key) };
    if !matches!(result, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND) {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    Ok(())
}
fn uninstall(exe: &Path) -> io::Result<()> {
    if message(
        "Uninstall synxclip for this user? Your clips, settings and separate downloads will be kept.",
        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
    ) != IDYES
    {
        return Ok(());
    }
    let _lock = crate::recorder_lock()
        .map_err(|_| io::Error::other("Quit synxclip from the system tray and try again."))?;
    let link = shortcut()?;
    // Only move the running image. Never recursively remove a program or media folder.
    let retired = env::temp_dir().join(format!(
        "synxclip-uninstalled-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    crate::windows::publish(exe, &retired)?;
    if let Err(e) = startup::relocate(exe, true).and_then(|_| unregister(&link, KEY)) {
        let _ = crate::windows::publish(&retired, exe);
        return Err(e);
    }
    let _ = fs::remove_dir(exe.parent().unwrap());
    // Windows may keep a mapped image locked until exit. In that case it
    // remains in the user's temporary folder for normal Windows cleanup.
    let _ = fs::remove_file(retired);
    Ok(())
}
fn dispatch() -> io::Result<bool> {
    let exe = env::current_exe()?;
    let dest = target();
    if env::args_os().any(|a| a == "--uninstall") {
        if !same_game(&exe, &dest) {
            return Err(io::Error::other(
                "Use Installed apps to uninstall synxclip.",
            ));
        }
        uninstall(&exe)?;
        return Ok(true);
    }
    if is_setup(&exe) {
        // Replacing the file does not change a copy that is already running.
        let running = crate::recorder_lock().is_err();
        let old = install::identity(&dest);
        place(&exe, &dest, &root().join("updates"))?;
        register(&dest, &shortcut()?, KEY, true)?;
        startup::relocate(&dest, false)?;
        if running && old != install::identity(&dest) {
            message(
                "synxclip is updated. Quit it from the system tray, then open it again to use the new version.",
                MB_OK | MB_ICONINFORMATION,
            );
        }
        Command::new(&dest).arg("--show").spawn()?;
        return Ok(true);
    }
    if same_game(&exe, &dest) {
        // Keep Windows' display version current after in-place updates.
        if let Err(e) = shortcut().and_then(|link| register(&dest, &link, KEY, false)) {
            eprintln!("Windows app registration failed: {e}");
        }
    }
    Ok(false)
}
pub fn handled() -> bool {
    dispatch().unwrap_or_else(|e| {
        message(&e.to_string(), MB_OK | MB_ICONERROR);
        true
    })
}
pub fn first_run() -> bool {
    let pending = root().join("setup.pending");
    pending.is_file()
        || (!startup::configured()
            && [
                root().join("settings.json"),
                root().parent().unwrap().join("ClipRune/settings.json"),
            ]
            .iter()
            .all(|p| matches!(p.try_exists(), Ok(false))))
}

pub fn setup_pending() -> PathBuf {
    root().join("setup.pending")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn download_names() {
        for n in [
            "synxclip-Setup.exe",
            "synxclip Setup (2).exe",
            "SYNXCLIP.SETUP.EXE",
        ] {
            assert!(is_setup(Path::new(n)))
        }
        for n in ["synxclip.exe", "synxclip-backup.exe", "unrelated setup.exe"] {
            assert!(!is_setup(Path::new(n)))
        }
    }
    #[test]
    fn isolated_install_repair_and_remove() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("synxclip registration {}", std::process::id()));
        fs::create_dir(&dir)?;
        let exe = dir.join("synxclip.exe");
        let link = dir.join("synxclip.lnk");
        let key = wide(OsStr::new(&format!(
            r"Software\synxclip-install-test-{}",
            std::process::id()
        )));
        let source = env::current_exe()?;
        place(&source, &exe, &dir)?;
        place(&source, &exe, &dir)?;
        assert_eq!(install::digest(&source)?, install::digest(&exe)?);
        register(&exe, &link, key.as_ptr(), true)?;
        assert!(link.metadata()?.len() > 0);
        assert_eq!(
            startup::read(key.as_ptr(), w!("UninstallString"))?.unwrap(),
            OsString::from(format!("\"{}\" --uninstall", exe.display()))
        );
        unregister(&link, key.as_ptr())?;
        assert!(!link.exists());
        assert_eq!(startup::read(key.as_ptr(), w!("DisplayName"))?, None);
        fs::write(&exe, b"unrelated file")?;
        assert!(place(&source, &exe, &dir).is_err());
        assert_eq!(fs::read(&exe)?, b"unrelated file");
        fs::remove_file(exe)?;
        fs::remove_dir(dir)
    }
}

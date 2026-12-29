use super::{Result, Version};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::{
    Win32::{
        Storage::FileSystem::*,
        UI::Shell::{CSIDL_DESKTOPDIRECTORY, SHGetFolderPathW},
    },
    core::w,
};

pub const WRITE: &str = "Could not install the update. Check folder permissions and free space.";
const INVALID: &str = "Update verification failed. The current version was kept.";
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
fn regular(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}
pub(crate) fn digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut sha = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in sha.finalize() {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    Ok(hex)
}

// Only read version resources. Do not execute code from a staged image.
pub fn identity(path: &Path) -> Option<Version> {
    if !regular(path) {
        return None;
    }
    let path = wide(path);
    // Both query results point into data, which stays alive for the entire query.
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        if size == 0 || size > 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        let block = data.as_mut_ptr().cast();
        if GetFileVersionInfoW(path.as_ptr(), 0, size, block) == 0 {
            return None;
        }
        let mut ptr = null_mut();
        let mut len = 0;
        if VerQueryValueW(
            block,
            w!("\\StringFileInfo\\040904b0\\ProductName"),
            &mut ptr,
            &mut len,
        ) == 0
            || len != 9
            || ptr.is_null()
            || std::slice::from_raw_parts(ptr.cast::<u16>(), 9)
                != "synxclip\0".encode_utf16().collect::<Vec<_>>()
        {
            return None;
        }
        if VerQueryValueW(block, w!("\\"), &mut ptr, &mut len) == 0
            || ptr.is_null()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let info = ptr.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        if info.dwSignature != 0xfeef04bd
            || info.dwFileType != VFT_APP as u32
            || info.dwFileVersionLS as u16 != 0
        {
            return None;
        }
        Some([
            (info.dwFileVersionMS >> 16) as u16,
            info.dwFileVersionMS as u16,
            (info.dwFileVersionLS >> 16) as u16,
        ])
    }
}

fn companion(exe: &Path, installed: &Path, desktop: &Path) -> Option<PathBuf> {
    let same = synxclip::settings::same_game;
    let other = if same(exe, installed) {
        desktop
    } else if same(exe, desktop) {
        installed
    } else {
        return None;
    };
    (regular(other)
        && !same(other, exe)
        && fs::metadata(other).ok()?.len() == fs::metadata(exe).ok()?.len()
        && digest(exe).ok()? == digest(other).ok()?)
    .then(|| other.to_owned())
}
pub fn matching_copy(exe: &Path) -> Option<PathBuf> {
    let installed =
        PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Programs/synxclip/synxclip.exe");
    let mut buf = [0u16; 260];
    // SHGetFolderPathW needs MAX_PATH wchar_t slots and includes a trailing NUL.
    if unsafe {
        SHGetFolderPathW(
            null_mut(),
            CSIDL_DESKTOPDIRECTORY as i32,
            null_mut(),
            0,
            buf.as_mut_ptr(),
        )
    } != 0
    {
        return None;
    }
    let end = buf.iter().position(|v| *v == 0)?;
    let desktop = PathBuf::from(OsString::from_wide(&buf[..end])).join("synxclip.exe");
    companion(exe, &installed, &desktop)
}

pub struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
impl Stage {
    pub fn new(exe: &Path) -> Result<(Self, File)> {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = exe.with_file_name(format!(".synxclip-{}-{id}.tmp", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)
            .map_err(|_| WRITE)?;
        Ok((Self(path), file))
    }
    pub fn verify(&self, version: Version, hash: &str) -> Result<()> {
        if regular(&self.0)
            && digest(&self.0).is_ok_and(|h| h.eq_ignore_ascii_case(hash))
            && identity(&self.0) == Some(version)
        {
            Ok(())
        } else {
            Err(INVALID)
        }
    }
    pub fn publish_new(self, path: &Path) -> Result<()> {
        crate::windows::publish(&self.0, path).map_err(|_| WRITE)
    }
    fn mirror(source: &Path, path: &Path, original: &str, hash: &str) -> Result<()> {
        let (stage, mut output) = Self::new(path)?;
        io::copy(&mut File::open(source).map_err(|_| WRITE)?, &mut output).map_err(|_| WRITE)?;
        output.sync_all().map_err(|_| WRITE)?;
        drop(output);
        if !regular(path)
            || digest(path).map_err(|_| WRITE)? != original
            || !digest(&stage.0)
                .map_err(|_| WRITE)?
                .eq_ignore_ascii_case(hash)
        {
            return Err(INVALID);
        }
        fs::rename(&stage.0, path).map_err(|_| WRITE)
    }
    pub fn install(
        self,
        exe: &Path,
        current: Version,
        backup_dir: &Path,
        mirror: Option<&Path>,
        hash: &str,
    ) -> Result<bool> {
        if identity(exe) != Some(current) {
            return Err(WRITE);
        }
        let original = digest(exe).map_err(|_| WRITE)?;
        // The backup must live on the same volume, including for redirected desktops.
        // ReplaceFileW needs write access to the staged file to merge file attributes.
        if !digest(&self.0)
            .map_err(|_| WRITE)?
            .eq_ignore_ascii_case(hash)
        {
            return Err(INVALID);
        }
        let backup = self.0.with_extension("bak");
        if backup.try_exists().unwrap_or(true) {
            return Err(WRITE);
        }
        let replaced = unsafe {
            ReplaceFileW(
                wide(exe).as_ptr(),
                wide(&self.0).as_ptr(),
                wide(&backup).as_ptr(),
                0,
                null_mut(),
                null_mut(),
            )
        };
        if replaced == 0 {
            #[cfg(test)]
            eprintln!("ReplaceFileW failed: {}", io::Error::last_os_error());
            // Windows can move the original before failing to move the replacement.
            if matches!(exe.try_exists(), Ok(false)) {
                let _ = crate::windows::publish(&backup, exe);
            }
            return Err(WRITE);
        }
        // One previous release per user. If it cannot move, keep it beside the EXE.
        let _ = fs::rename(&backup, backup_dir.join("previous.exe.bak"));
        Ok(mirror.is_none_or(|path| Self::mirror(exe, path, &original, hash).is_ok()))
    }
}

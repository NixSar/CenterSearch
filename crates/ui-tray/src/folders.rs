//! Folders the tray app uses: the user settings folder and, on Windows,
//! the system's own folder. Worked out from the system, never from
//! environment variables.

use std::io;
use std::path::PathBuf;

/// The user settings folder: `%APPDATA%\CenterSearch` on Windows,
/// `~/.config/centersearch` on Linux.
pub fn user_settings() -> io::Result<PathBuf> {
    imp::user_settings()
}

#[cfg(windows)]
pub use imp::{user_temp, windows_folder};

#[cfg(not(windows))]
pub use imp::home;

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::ptr::null_mut;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_RoamingAppData, FOLDERID_Windows, KF_FLAG_DEFAULT,
        SHGetKnownFolderPath,
    };

    /// The account's own temporary folder, which no other account can write
    /// to: `%LOCALAPPDATA%\Temp`, whatever `TEMP` says.
    pub fn user_temp() -> io::Result<PathBuf> {
        Ok(known_folder(&FOLDERID_LocalAppData)?.join("Temp"))
    }

    pub fn user_settings() -> io::Result<PathBuf> {
        Ok(known_folder(&FOLDERID_RoamingAppData)?.join("CenterSearch"))
    }

    /// The Windows folder, normally `C:\Windows`.
    pub fn windows_folder() -> io::Result<PathBuf> {
        known_folder(&FOLDERID_Windows)
    }

    fn known_folder(id: &windows_sys::core::GUID) -> io::Result<PathBuf> {
        let mut p: *mut u16 = null_mut();
        // SAFETY: the folder id is a valid constant; `p` is a valid out
        // pointer; no user token.
        let hr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, null_mut(), &mut p) };
        if hr < 0 || p.is_null() {
            if !p.is_null() {
                // SAFETY: allocated by the call, which documents CoTaskMemFree.
                unsafe { CoTaskMemFree(p.cast()) };
            }
            return Err(io::Error::from_raw_os_error(hr));
        }
        let mut len = 0;
        // SAFETY: the call returns a zero-terminated string.
        while unsafe { *p.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` characters were just read through.
        let path = OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) });
        // SAFETY: as above.
        unsafe { CoTaskMemFree(p.cast()) };
        Ok(PathBuf::from(path))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    /// The home folder from the system's user list, for the user this
    /// program runs as (the owner of `/proc/self`).
    pub fn home() -> io::Result<PathBuf> {
        let uid = std::fs::metadata("/proc/self")?.uid();
        let list = std::fs::read_to_string("/etc/passwd")?;
        home_of(&list, uid)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "this user has no home folder"))
    }

    pub fn user_settings() -> io::Result<PathBuf> {
        Ok(home()?.join(".config").join("centersearch"))
    }

    /// The home folder of user `uid` in a list in the form of `/etc/passwd`.
    pub(super) fn home_of(list: &str, uid: u32) -> Option<PathBuf> {
        list.lines().find_map(|line| {
            let f: Vec<&str> = line.split(':').collect();
            (f.len() >= 7 && f[2].parse() == Ok(uid) && f[5].starts_with('/'))
                .then(|| PathBuf::from(f[5]))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_folder_is_found() {
        let p = user_settings().unwrap();
        assert!(p.is_absolute());
        assert!(p.ends_with("CenterSearch") || p.ends_with("centersearch"));
    }

    #[cfg(not(windows))]
    #[test]
    fn home_from_the_user_list() {
        let list =
            "root:x:0:0:root:/root:/bin/sh\nann:x:1000:1000::/home/ann:/bin/bash\nbad:x:1001\n";
        assert_eq!(imp::home_of(list, 1000), Some(PathBuf::from("/home/ann")));
        assert_eq!(imp::home_of(list, 1001), None);
        assert_eq!(imp::home_of(list, 5), None);
    }
}

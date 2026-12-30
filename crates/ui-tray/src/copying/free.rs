//! How much room a folder's drive has for this account.
#![allow(unsafe_code)]

use std::io;
use std::path::Path;

#[cfg(windows)]
pub fn bytes(folder: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: the path ends in a zero; `free` is a valid out pointer, the
    // others are not asked for.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

#[cfg(not(windows))]
pub fn bytes(folder: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: plain data, filled by the call.
    let mut about: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path ends in a zero and lives through the call; `about`
    // is a valid out pointer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut about) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(about.f_bavail.saturating_mul(about.f_frsize))
}

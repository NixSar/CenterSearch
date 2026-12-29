//! The calls into Windows that the access service needs.

pub mod account;
mod chip;
mod folder;
pub mod key;
pub mod manager;
mod ordinary;
pub mod start;
pub mod worker;

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{KF_FLAG_DEFAULT, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath};

pub use folder::{is_private, private_folder};

/// Does `work` until it succeeds, for 20 seconds: a program that just ended
/// may hold its file for a moment longer.
pub fn patiently(work: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let since = Instant::now();
    loop {
        match work() {
            Err(_) if since.elapsed() < Duration::from_secs(20) => {
                std::thread::sleep(Duration::from_millis(200));
            }
            done => return done,
        }
    }
}

/// Deletes `folder` with everything in it, if it is there.
pub fn delete(folder: &Path) -> io::Result<()> {
    patiently(|| match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    })
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// The error of the call before, when it says it failed.
fn done(ok: i32) -> io::Result<()> {
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Fills `bytes` with random ones.
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    // SAFETY: the buffer is writable for the length given; no provider is
    // named, as the flag wants it.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    match status {
        0 => Ok(()),
        _ => Err(io::Error::other("Windows gave no random bytes")),
    }
}

/// One of the system's folders, or, with a token, one of its account's,
/// which may be anywhere: it is not looked at here.
pub fn known_folder(
    id: &windows_sys::core::GUID,
    token: Option<&start::Token>,
) -> io::Result<PathBuf> {
    let flags = match token {
        Some(_) => KF_FLAG_DONT_VERIFY,
        None => KF_FLAG_DEFAULT,
    };
    let token: HANDLE = token.map_or(null_mut(), start::Token::raw);
    let mut path: *mut u16 = null_mut();
    // SAFETY: `id` and `path` live through the call; the token is open.
    let hr = unsafe { SHGetKnownFolderPath(id, flags as u32, token, &mut path) };
    let found = (hr >= 0 && !path.is_null()).then(|| {
        let mut len = 0;
        // SAFETY: the call gave a text that ends in a zero.
        while unsafe { *path.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` characters were just read.
        let text = unsafe { std::slice::from_raw_parts(path, len) };
        PathBuf::from(OsString::from_wide(text))
    });
    // SAFETY: to be freed also after a failure, as the call's documentation
    // says; null is fine.
    unsafe { CoTaskMemFree(path.cast()) };
    found.ok_or_else(|| io::Error::from_raw_os_error(hr))
}

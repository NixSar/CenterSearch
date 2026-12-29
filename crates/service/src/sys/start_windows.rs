//! Windows `install` and `uninstall`, for the account that runs them: the
//! tray app starts at sign-in and starts the account's service when it does
//! not run. With administrator rights the access service starts it with the
//! computer.

use std::ffi::OsStr;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE_FLAG_INHERIT, SetHandleInformation,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::windows::{ask_to_stop, wide};

/// Where Windows keeps what starts at the account's sign-in.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "CenterSearch";
/// How long a service that saves its index may take to stop, and one to
/// start.
const LONGEST: Duration = Duration::from_secs(120);

/// Whether `path` can go into a command line between quotation marks.
pub(crate) fn plain_path(path: &Path) -> bool {
    path.is_absolute()
        && !path.components().any(|c| c == Component::ParentDir)
        && path
            .to_str()
            .is_some_and(|s| !s.contains(|c: char| c.is_control() || c == '"'))
}

fn code(status: u32) -> io::Result<()> {
    match status {
        ERROR_SUCCESS => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// What Windows runs at the sign-in.
fn sign_in_command(tray: &Path) -> String {
    format!("\"{}\" {}", tray.display(), crate::AT_SIGN_IN)
}

/// Starts the service now, and the tray app from now on at sign-in.
pub(crate) fn add(program: &Path, tray: &Path) -> io::Result<()> {
    let (key, name) = (wide(OsStr::new(RUN)), wide(OsStr::new(VALUE)));
    let command = wide(OsStr::new(&sign_in_command(tray)));
    // SAFETY: the texts end in a zero and live through the call, which reads
    // as many bytes as the command has.
    code(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            command.as_ptr().cast(),
            size_of_val(&command[..]) as u32,
        )
    })?;
    start(program)
}

/// The tray app no longer starts at sign-in.
pub(crate) fn remove() -> io::Result<()> {
    let (key, name) = (wide(OsStr::new(RUN)), wide(OsStr::new(VALUE)));
    // SAFETY: both texts end in a zero and live through the call.
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        status => code(status),
    }
}

fn runs() -> io::Result<bool> {
    channel::is_held(&channel::default_name()?)
}

/// Waits until the service runs, or no longer does; `gone` tells that it will
/// not come.
fn wait_until(running: bool, mut gone: impl FnMut() -> bool) -> io::Result<()> {
    let since = Instant::now();
    while runs()? != running {
        if gone() {
            return Err(io::Error::other("it ended at once; see its log"));
        }
        if since.elapsed() > LONGEST {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Stops the account's service, if it runs, and waits until it has saved.
pub(crate) fn stop() -> io::Result<()> {
    if !runs()? {
        return Ok(());
    }
    ask_to_stop()?;
    wait_until(false, || false)
}

/// Programs started from here on do not get this one's input and output,
/// which whoever started it waits on or wants to delete.
fn keep_own_output() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain calls; one that is not there is refused.
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Starts the account's service `program` unless it runs. With
/// administrator rights the access service starts it, so that it goes on
/// after the account signs out.
fn start(program: &Path) -> io::Result<()> {
    if runs()? {
        return Ok(());
    }
    let folders = crate::Folders::release()?;
    let with_access = matches!(
        crate::install::administrator_rights(&folders),
        Ok(Some(true))
    );
    if with_access && access::client::Access::here().start().is_ok() {
        return wait_until(true, || false);
    }
    // An installer run as administrator does not pass its rights on.
    if let Some(started) = access::without_administrator_rights(program, "service")? {
        return wait_until(true, || started.ended());
    }
    keep_own_output();
    let mut service = Command::new(program);
    service.arg("service").creation_flags(CREATE_NO_WINDOW);
    service.stdin(Stdio::null()).stdout(Stdio::null());
    let mut service = service.stderr(Stdio::null()).spawn()?;
    wait_until(true, || matches!(service.try_wait(), Ok(Some(_))))
}

/// Starts the account's service `program`, unless it runs or this is not the
/// CenterSearch that starts at the account's sign-in.
pub fn start_installed(program: &Path) -> io::Result<()> {
    let (key, name) = (wide(OsStr::new(RUN)), wide(OsStr::new(VALUE)));
    let mut command = [0u16; 1024];
    let mut bytes = size_of_val(&command) as u32;
    // SAFETY: both names end in a zero; the buffer holds `bytes` bytes.
    code(unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            command.as_mut_ptr().cast(),
            &mut bytes,
        )
    })?;
    let end = command.iter().position(|c| *c == 0).unwrap_or(0);
    let own = sign_in_command(&program.with_file_name("centersearch-tray.exe"));
    if !String::from_utf16_lossy(&command[..end]).eq_ignore_ascii_case(&own) {
        return Err(io::Error::other("this CenterSearch is not installed"));
    }
    start(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_starts_the_tray_app_from_its_full_path() {
        let tray =
            Path::new(r"C:\Users\a b\AppData\Local\Programs\CenterSearch\centersearch-tray.exe");
        assert!(plain_path(tray));
        assert_eq!(
            sign_in_command(tray),
            format!("\"{}\" --at-sign-in", tray.display())
        );
        for odd in ["centersearch-tray.exe", r"C:\a\..\b.exe", "C:\\a\"b.exe"] {
            assert!(!plain_path(Path::new(odd)), "{odd}");
        }
    }
}

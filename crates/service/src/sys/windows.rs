//! Stop requests and folders on Windows.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACL, CheckTokenMembership, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
    FILE_NAME_OPENED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW,
    GetFileInformationByHandle, GetFinalPathNameByHandleW, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    WRITE_OWNER,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::ErrorReporting::{
    WerRegisterExcludedMemoryBlock, WerUnregisterExcludedMemoryBlock,
};
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::Memory::{VirtualLock, VirtualUnlock};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, FOLDERID_System, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows_sys::core::BOOL;

pub(super) fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// This machine's name on the network; empty when the system does not
/// say.
pub fn host_name() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer is valid for `len` units; on success `len` is
    // the number of units written, without the ending zero.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

static STOP: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Console events after which Windows ends the program as soon as the
/// handler returns: the console closed (CTRL_CLOSE_EVENT), sign-out
/// (CTRL_LOGOFF_EVENT), shutdown (CTRL_SHUTDOWN_EVENT).
const ENDING_EVENTS: [u32; 3] = [2, 5, 6];

unsafe extern "system" fn console_handler(ctrl: u32) -> BOOL {
    STOP.store(true, Ordering::SeqCst);
    if ENDING_EVENTS.contains(&ctrl) {
        // Give the stop (and the index save) time to finish; Windows ends
        // the program after its own limit regardless.
        let start = Instant::now();
        while !STOPPED.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(20) {
            thread::sleep(Duration::from_millis(50));
        }
    }
    1
}

/// Called once the service has stopped and saved.
pub fn mark_stopped() {
    STOPPED.store(true, Ordering::SeqCst);
}

/// The event that asks the service of this account to stop, whichever session
/// it runs in.
fn stop_event() -> io::Result<Vec<u16>> {
    let me = channel::current_user()?;
    Ok(wide(OsStr::new(&format!(r"Global\CenterSearch-stop-{me}"))))
}

/// Ctrl+C, closing the console window and [`ask_to_stop`] ask the program to
/// stop.
pub fn watch_stop_signals() {
    // SAFETY: the handler is a plain function living for the whole run.
    unsafe { SetConsoleCtrlHandler(Some(console_handler), 1) };
    let made = (|| {
        let name = stop_event()?;
        let sd = Descriptor::from_sddl(&own_sddl(&channel::current_user()?))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        // SAFETY: the name ends in a zero; `sa` and its descriptor live
        // through the call.
        let event = unsafe { CreateEventW(&sa, 0, 0, name.as_ptr()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(event))
    })();
    let watched = made.and_then(|event| {
        thread::Builder::new().name("stop".into()).spawn(move || {
            let event = event;
            // SAFETY: the event is open while `event` lives.
            if unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
                request_stop();
            }
        })
    });
    if let Err(e) = watched {
        report_failure(&format!("CenterSearch cannot be asked to stop: {e}"));
    }
}

/// Asks the running service of this account to stop; it saves first.
pub(super) fn ask_to_stop() -> io::Result<()> {
    let name = stop_event()?;
    // SAFETY: the name ends in a zero; the handle is closed by `Handle`.
    let event = Handle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) });
    // SAFETY: the event is open when it is not null.
    if event.0.is_null() || unsafe { SetEvent(event.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Asks this program to stop, as Ctrl+C would: [`wait_for_stop`] returns.
pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
}

/// Calls `then` on a thread of its own once the process `pid` has ended.
/// `Ok(false)`: there is no such process (it already ended), and `then`
/// is not called. The process is held from this call on, so its number
/// cannot pass to another process meanwhile.
pub fn when_process_ends(pid: u32, then: impl FnOnce() + Send + 'static) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    // SAFETY: plain call; the handle is checked before use.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(false)
        } else {
            Err(e)
        };
    }
    // A process that has ended can still be opened while some other
    // program holds it (the PowerShell that started the window does, for a
    // moment): it counts as ended too.
    // SAFETY: `process` is open with SYNCHRONIZE; a wait of 0 only looks.
    if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
        // SAFETY: closed once; not used after.
        unsafe { CloseHandle(process) };
        return Ok(false);
    }
    // A handle is a number the system gives; it is passed as one.
    let held = process as usize;
    thread::Builder::new()
        .name("window-process".into())
        .spawn(move || {
            let process = held as HANDLE;
            // SAFETY: `process` is open with SYNCHRONIZE until closed here.
            let waited = unsafe { WaitForSingleObject(process, INFINITE) };
            // SAFETY: closed once, after the wait.
            unsafe { CloseHandle(process) };
            if waited == WAIT_OBJECT_0 {
                then();
            }
        })
        .map(|_| true)
        .inspect_err(|_| {
            // SAFETY: the thread did not start, so the handle is still ours.
            unsafe { CloseHandle(held as HANDLE) };
        })
}

/// Waits until the program is asked to stop.
pub fn wait_for_stop() {
    while !STOP.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
}

/// Nothing to do on Windows: the folders' access lists keep files private.
pub fn private_files() {}

/// Where the window keeps the files of the account `user`, which is this
/// program's.
pub(crate) fn window_folder(user: &str) -> Option<PathBuf> {
    channel::current_user().ok().filter(|me| me == user)?;
    let folder = known_folder(&FOLDERID_RoamingAppData).ok()?;
    Some(folder.join("CenterSearch"))
}

/// Nothing to report: nobody waits for it.
pub fn report_running() {}

/// Where this account's programs keep what stays on this computer.
pub(crate) fn local_data() -> io::Result<PathBuf> {
    known_folder(&FOLDERID_LocalAppData)
}

/// The room for more on the drive a folder is on.
pub(crate) fn free_bytes(folder: &Path) -> io::Result<u64> {
    let path = wide(folder.as_os_str());
    let mut free = 0;
    // SAFETY: the path ends in a zero; `free` is a valid out pointer, the
    // others are not asked for.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// The path of an open file, without links on the way.
pub(crate) fn real_path(file: &std::fs::File) -> io::Result<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    let mut path = vec![0u16; 32 * 1024];
    // The second for a share that does not tell the names on the way.
    for kind in [FILE_NAME_NORMALIZED, FILE_NAME_OPENED] {
        // SAFETY: the handle is open while `file` is borrowed; `path` is
        // writable for the length given.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                kind,
            )
        } as usize;
        if len > 0 && len < path.len() {
            return Ok(PathBuf::from(OsString::from_wide(&path[..len])));
        }
    }
    Err(io::Error::last_os_error())
}

/// A security id as text.
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: the caller guarantees `sid`; `text` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: the call returns a zero-terminated string.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters were just read.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by the call, which documents LocalFree.
    unsafe { LocalFree(text.cast()) };
    Ok(s)
}

/// The folder of Windows' own programs, normally `C:\Windows\System32`.
pub(crate) fn system_folder() -> io::Result<PathBuf> {
    known_folder(&FOLDERID_System)
}

/// Keeps this memory out of the page file and of crash reports, or gives
/// it back. What cannot be kept is left as it is.
pub(crate) fn keep_in(start: *const u8, len: usize, on: bool) {
    // SAFETY: the range is mapped memory of this process; none of the
    // calls reads or changes what is in it.
    unsafe {
        if on {
            VirtualLock(start.cast(), len);
            WerRegisterExcludedMemoryBlock(start.cast(), len as u32);
        } else {
            WerUnregisterExcludedMemoryBlock(start.cast());
            VirtualUnlock(start.cast(), len);
        }
    }
}

pub(super) fn known_folder(id: &windows_sys::core::GUID) -> io::Result<PathBuf> {
    let mut p: *mut u16 = null_mut();
    // SAFETY: the folder id is a valid constant; `p` is a valid out
    // pointer; no token means this program's own account.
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

/// A security descriptor made from SDDL text, freed when dropped.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let text = wide(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `text` is zero-terminated; `sd` is a valid out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion, which documents LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

/// The account owns it, and it, the system account and the administrators
/// have full control, passed on to everything inside; nobody else.
fn own_sddl(user: &str) -> String {
    format!("O:{user}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})")
}

/// A file or folder handle, closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by this module, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for Handle {}

/// Opens the file or folder itself, never what a link or junction points
/// to, with the rights to read and set its access list and those in `more`.
fn open_no_follow(path: &Path, more: u32) -> io::Result<Handle> {
    let p = wide(path.as_os_str());
    // SAFETY: `p` is zero-terminated; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            p.as_ptr(),
            READ_CONTROL | WRITE_DAC | more,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(h))
}

/// Whether the opened item is a plain file or folder, not one that leads
/// elsewhere, of the account `user`. What an administrator's programs make
/// may belong to the administrators. Anything that cannot be read counts as
/// not.
fn is_own(h: &Handle, user: &str) -> bool {
    // SAFETY: plain data, filled by the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open; `info` is a valid out pointer.
    if unsafe { GetFileInformationByHandle(h.0, &mut info) } == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return false;
    }
    owner_is(h, user)
        || owned_by(h, |owner| {
            // SAFETY: `owned_by` gives a valid SID.
            unsafe {
                IsWellKnownSid(owner, WinLocalSystemSid) != 0
                    || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
            }
        })
}

fn owner_is(h: &Handle, user: &str) -> bool {
    owned_by(h, |owner| {
        // SAFETY: `owned_by` gives a valid SID.
        unsafe { sid_string(owner) }.is_ok_and(|owner| owner.eq_ignore_ascii_case(user))
    })
}

/// What `is` says of the opened item's owner; no owner that can be read: no.
fn owned_by(h: &Handle, is: impl Fn(PSID) -> bool) -> bool {
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is open; the out pointers are valid; the parts
    // not asked for may be null.
    let err = unsafe {
        GetSecurityInfo(
            h.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return false;
    }
    // `owner` points into it.
    let _sd = Descriptor(sd);
    is(owner)
}

/// Gives the item at `path`, opened as `h`, this account's owner and access
/// list, in place of the rights it had.
fn make_own(path: &Path, h: &Handle, user: &str) -> io::Result<()> {
    set_own(h, user, DACL_SECURITY_INFORMATION)?;
    if owner_is(h, user) {
        return Ok(());
    }
    // An account may always change the list of what it owns, and the owner
    // only where the list, by now its own, lets it.
    let h = open_no_follow(path, WRITE_OWNER)?;
    set_own(&h, user, OWNER_SECURITY_INFORMATION)
}

/// Sets the owner or the access list, as `what` says.
fn set_own(h: &Handle, user: &str, what: u32) -> io::Result<()> {
    let sd = Descriptor::from_sddl(&own_sddl(user))?;
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let (mut present, mut defaulted) = (0, 0);
    // SAFETY: the descriptor is valid; the out pointers are valid; the
    // owner and list point into the descriptor, alive until the end; the
    // handle is open.
    let err = unsafe {
        if GetSecurityDescriptorOwner(sd.0, &mut owner, &mut defaulted) == 0
            || GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) == 0
        {
            return Err(io::Error::last_os_error());
        }
        SetSecurityInfo(
            h.0,
            SE_FILE_OBJECT,
            match what {
                DACL_SECURITY_INFORMATION => what | PROTECTED_DACL_SECURITY_INFORMATION,
                _ => what,
            },
            owner,
            null_mut(),
            dacl,
            null(),
        )
    };
    match err {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Creates the folder if missing and closes it to other accounts. One that
/// belongs to another account, or leads elsewhere, is refused.
pub(crate) fn own_folder(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let me = channel::current_user()?;
    let h = open_no_follow(dir, 0)?;
    if !is_own(&h, &me) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another account", dir.display()),
        ));
    }
    make_own(dir, &h, &me)
}

/// Writes an error to the Windows event log (Event Viewer, Windows Logs,
/// Application, source "CenterSearch"), for what happens before the log
/// file can be written: a service has no console to print to. Failures
/// are ignored; there is nowhere left to report them.
pub fn report_failure(message: &str) {
    let source = wide(OsStr::new("CenterSearch"));
    let text = wide(OsStr::new(message));
    // SAFETY: both strings are zero-terminated and live through the
    // calls; the handle is closed once.
    unsafe {
        let h = RegisterEventSourceW(null(), source.as_ptr());
        if h.is_null() {
            return;
        }
        let strings = [text.as_ptr()];
        ReportEventW(
            h,
            EVENTLOG_ERROR_TYPE,
            0,
            0,
            null_mut(),
            1,
            0,
            strings.as_ptr(),
            null(),
        );
        DeregisterEventSource(h);
    }
}

/// Whether this program runs with administrator rights (on Windows with
/// user account control: started with "Run as administrator").
pub fn is_admin() -> bool {
    // SECURITY_MAX_SID_SIZE (68 bytes), aligned for the SID's 32-bit parts.
    let mut sid = [0u32; 17];
    let mut size = size_of_val(&sid) as u32;
    let mut member: BOOL = 0;
    // SAFETY: `sid` is writable for `size` bytes; no domain sid is needed
    // for a built-in group; a null token means this thread's or process's
    // own; `member` is a valid out pointer.
    unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        ) != 0
            && CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut member) != 0
            && member != 0
    }
}

/// Closes a file this program wrote to other accounts.
pub fn secure_file(path: &Path) -> io::Result<()> {
    make_own(path, &open_no_follow(path, 0)?, &channel::current_user()?)
}

/// This thread's work waits for everybody else's.
pub(crate) fn work_in_background() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
    };
    // SAFETY: the handle stands for the calling thread and is not closed.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_closed_to_other_accounts_and_one_that_leads_elsewhere_is_refused() {
        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join("own-folder");
        let _ = std::fs::remove_dir_all(&dir);
        let me = channel::current_user().unwrap();
        // Twice, as at two starts; what is in it stays.
        own_folder(&dir).unwrap();
        let file = dir.join("names");
        std::fs::write(&file, "x").unwrap();
        own_folder(&dir).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
        secure_file(&file).unwrap();
        let h = open_no_follow(&dir, 0).unwrap();
        assert!(is_own(&h, &me));
        // Windows' own folder is TrustedInstaller's.
        assert!(open_no_follow(&system_folder().unwrap(), 0).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

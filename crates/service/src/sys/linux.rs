//! Stop signals and folders on Linux.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn stop_set() -> libc::sigset_t {
    // SAFETY: the set is initialised by `sigemptyset` before use.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        set
    }
}

/// Holds back the stop signals (Ctrl+C, systemd's stop) so
/// [`wait_for_stop`] receives them. Call before starting any thread.
pub fn watch_stop_signals() {
    let set = stop_set();
    // SAFETY: `set` is a valid signal set; the old mask is not wanted.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
}

/// Where the window keeps the files of the account `user`; `None` when it
/// has no home folder.
pub(crate) fn window_folder(user: &str) -> Option<PathBuf> {
    let home = fs_network::home_of(user.parse().ok()?)?;
    Some(home.join(".config").join("centersearch"))
}

/// The path of an open file, without links on the way.
pub(crate) fn real_path(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Asks this program to stop, as systemd's stop would: [`wait_for_stop`]
/// returns. The signal goes to the whole program, so the thread waiting in
/// `sigwait` receives it.
pub fn request_stop() {
    // SAFETY: `kill` on this program's own id with a stop signal it holds
    // back for `sigwait`.
    unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
}

/// Calls `then` on a thread of its own once the process `pid` has ended.
/// `Ok(false)`: there is no such process (it already ended), and `then`
/// is not called. Uses a process handle (`pidfd_open`, Linux 5.3 and
/// later), so the number cannot pass to another process meanwhile; on an
/// older system it looks every half second whether the number is in use.
pub fn when_process_ends(pid: u32, then: impl FnOnce() + Send + 'static) -> io::Result<bool> {
    // 0 is no process (`kill(0, ...)` would mean this process group), as
    // on Windows.
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return Ok(false);
    };
    if pid == 0 {
        return Ok(false);
    }
    // SAFETY: plain system call with two numbers; the result is checked.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::ESRCH) => return Ok(false),
            Some(libc::ENOSYS) => {}
            _ => return Err(e),
        }
        if !alive(pid) {
            return Ok(false);
        }
        std::thread::Builder::new()
            .name("window-process".into())
            .spawn(move || {
                while alive(pid) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                then();
            })?;
        return Ok(true);
    }
    let fd = fd as libc::c_int;
    let started = std::thread::Builder::new()
        .name("window-process".into())
        .spawn(move || {
            let mut p = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // The handle becomes readable when the process ends.
            let ended = loop {
                // SAFETY: `p` lives through the call; one entry; no time
                // limit.
                let r = unsafe { libc::poll(&mut p, 1, -1) };
                if r > 0 {
                    break true;
                }
                if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break false;
                }
            };
            // SAFETY: closed once, after the wait.
            unsafe { libc::close(fd) };
            if ended {
                then();
            }
        });
    if let Err(e) = started {
        // SAFETY: the thread did not start, so the handle is still ours.
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(true)
}

/// Whether a process with this number exists (`kill` with signal 0 sends
/// nothing; it only checks).
fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 is a check only.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Waits until the program is asked to stop.
pub fn wait_for_stop() {
    let set = stop_set();
    let mut sig = 0;
    // SAFETY: `set` and `sig` are valid for the call.
    unsafe { libc::sigwait(&set, &mut sig) };
}

/// Nothing more to do: under systemd, standard error already goes to the
/// journal.
pub fn report_failure(_message: &str) {}

/// The room for more on the drive a folder is on.
pub(crate) fn free_bytes(folder: &Path) -> io::Result<u64> {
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

/// Whether this program runs as root.
pub fn is_admin() -> bool {
    // SAFETY: plain call, no memory involved.
    unsafe { libc::geteuid() == 0 }
}

/// Readable and writable by its owner only.
pub fn secure_file(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

/// This machine's name on the network; empty when the system does not
/// say.
pub fn host_name() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Nothing to do: the signal is waited for on the main thread.
pub fn mark_stopped() {}

/// Nothing to report: systemd sees the program running.
pub fn report_running() {}

/// Files this program creates are readable by its own account only: the
/// index lists every file name on the machine. Its memory, which holds keys,
/// is closed to the account's other programs, and a crash leaves no copy.
pub fn private_files() {
    // SAFETY: plain calls, no memory involved.
    unsafe {
        libc::umask(0o077);
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

/// Keeps this memory out of the swap space and of crash dumps, or gives it
/// back. What cannot be kept is left as it is.
pub(crate) fn keep_in(start: *const u8, len: usize, on: bool) {
    // SAFETY: the range is mapped memory of this process, whole pages;
    // none of the calls changes what is in it.
    unsafe {
        let at = start.cast_mut().cast();
        if on {
            libc::mlock(at, len);
            libc::madvise(at, len, libc::MADV_DONTDUMP);
        } else {
            libc::madvise(at, len, libc::MADV_DODUMP);
            libc::munlock(at, len);
        }
    }
}

/// Creates the folder if missing and closes it to other accounts. One that
/// belongs to another account is refused.
pub(crate) fn own_folder(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    fs::create_dir_all(dir)?;
    // SAFETY: plain call, no memory involved.
    if fs::metadata(dir)?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another account", dir.display()),
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// This thread's work waits for everybody else's.
pub(crate) fn work_in_background() {
    const NICE: libc::c_int = 15;
    // SAFETY: only numbers are handed over; 0 stands for the calling thread.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, NICE) };
}

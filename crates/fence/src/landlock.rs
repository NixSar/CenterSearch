//! Which files a program opens: Landlock (Linux 5.13 and later).

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const EXECUTE: u64 = 1;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
/// Every right of the first version: reading, writing, making, removing.
const ALL: u64 = (1 << 13) - 1;
/// Emptying files (Linux 6.2 and later).
const TRUNCATE: u64 = 1 << 14;
const TRUNCATE_FROM: libc::c_long = 3;
/// Commands to devices (Linux 6.10 and later).
const COMMAND: u64 = 1 << 15;
const COMMAND_FROM: libc::c_long = 5;
/// Signals to programs outside, and sockets without a file (Linux 6.12 and
/// later).
const OUTSIDE: u64 = 0b11;
const OUTSIDE_FROM: libc::c_long = 6;

const READ: u64 = READ_FILE | READ_DIR;
const RUN: u64 = READ | EXECUTE;

/// The system's programs and libraries, among them the graphics drivers'.
const LIBRARIES: [&str; 8] = [
    "/usr",
    "/lib",
    "/lib64",
    "/nix/store",
    "/gnu/store",
    "/run/opengl-driver",
    "/opt/amdgpu",
    "/opt/amdgpu-pro",
];
/// What the loader, the graphics drivers and the runtime read.
const READABLE: [&str; 9] = [
    "/etc/ld.so.cache",
    "/etc/vulkan",
    "/etc/localtime",
    "/sys",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/stat",
    "/proc/driver",
    "/proc/sys/vm",
];
/// What looking up a server's name and checking its certificate read.
const FOR_NETWORK: [&str; 10] = [
    "/etc/resolv.conf",
    "/run/systemd/resolve",
    "/etc/nsswitch.conf",
    "/etc/hosts",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
];
/// The devices a program may use, besides those named "nvidia…".
const DEVICES: [&str; 6] = [
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/dri",
    "/dev/kfd",
];

#[repr(C)]
struct Handled {
    access_fs: u64,
    access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct Beneath {
    allowed: u64,
    parent: libc::c_int,
}

/// What a program may open.
pub struct Files {
    rules: OwnedFd,
}

/// Opens a path only to name it; safe between fork and exec.
fn name(path: &std::ffi::CStr) -> io::Result<OwnedFd> {
    // SAFETY: a valid C string; the result is checked and owned.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Adds one rule; safe between fork and exec.
fn allow(rules: libc::c_int, beneath: &OwnedFd, allowed: u64) -> io::Result<()> {
    let rule = Beneath {
        allowed,
        parent: beneath.as_raw_fd(),
    };
    const PATH_BENEATH: libc::c_int = 1;
    // SAFETY: `rule` has the layout the call takes and lives through it.
    let done = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            rules,
            PATH_BENEATH,
            std::ptr::from_ref(&rule),
            0,
        )
    };
    if done != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Files {
    /// `None` where the kernel has no Landlock. `own`: the program's
    /// folders, which it may read and run.
    pub fn new(own: &[&Path], network: bool) -> io::Result<Option<Self>> {
        const VERSION: libc::c_uint = 1;
        // SAFETY: asks for the version only; no memory is involved.
        let version = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<Handled>(),
                0usize,
                VERSION,
            )
        };
        if version < 1 {
            return Ok(None);
        }
        // An older kernel takes the longer record as long as what it does not
        // know is 0.
        let from = |first, right| if version >= first { right } else { 0 };
        let command = from(COMMAND_FROM, COMMAND);
        let handled = Handled {
            access_fs: ALL | from(TRUNCATE_FROM, TRUNCATE) | command,
            access_net: 0,
            scoped: from(OUTSIDE_FROM, OUTSIDE),
        };
        // SAFETY: `handled` has the size given and lives through the call.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::from_ref(&handled),
                size_of::<Handled>(),
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: new, open and owned by nothing else.
        let rules = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
        let files = Self { rules };
        for dir in own {
            files.add(dir, RUN)?;
        }
        // What this system does not have is left out.
        let there = |path: &str, rights: u64| match files.add(Path::new(path), rights) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
        LIBRARIES.iter().try_for_each(|p| there(p, RUN))?;
        READABLE.iter().try_for_each(|p| there(p, READ))?;
        if network {
            FOR_NETWORK.iter().try_for_each(|p| there(p, READ))?;
        }
        let device = READ | WRITE_FILE | command;
        DEVICES.iter().try_for_each(|p| there(p, device))?;
        for entry in std::fs::read_dir("/dev")?.flatten() {
            if entry.file_name().as_bytes().starts_with(b"nvidia") {
                files.add(&entry.path(), device)?;
            }
        }
        Ok(Some(files))
    }

    fn add(&self, path: &Path, rights: u64) -> io::Result<()> {
        let c = CString::new(path.as_os_str().as_bytes())?;
        // The rights on a folder's list are for folders only.
        let rights = if std::fs::metadata(path)?.is_dir() {
            rights
        } else {
            rights & !READ_DIR
        };
        allow(self.rules.as_raw_fd(), &name(&c)?, rights)
    }

    /// See [`crate::Fence::put_on`].
    pub fn put_on(&self) -> io::Result<()> {
        let rules = self.rules.as_raw_fd();
        // Its own entry, which the runtime reads its stack's place from.
        allow(rules, &name(c"/proc/self")?, READ)?;
        // SAFETY: plain system call with two numbers.
        if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, rules, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    /// Runs `cat` on the file, shut in.
    fn reads(file: &Path, own: &Path, network: bool) -> Option<bool> {
        let files = Files::new(&[own], network).unwrap()?;
        let mut cmd = Command::new("/bin/cat");
        cmd.arg(file).stdout(std::process::Stdio::null());
        // SAFETY: only system calls that are safe between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                files.put_on()
            });
        }
        Some(cmd.status().unwrap().success())
    }

    #[test]
    fn a_shut_in_program_reads_its_own_folder_and_no_other() {
        let dir = std::env::temp_dir().join(format!("cs-fence-{}", std::process::id()));
        let (own, other) = (dir.join("own"), dir.join("other"));
        for d in [&own, &other] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("file"), "text").unwrap();
        }
        if let Some(read) = reads(&own.join("file"), &own, false) {
            assert!(read);
            assert_eq!(reads(&other.join("file"), &own, false), Some(false));
            let (hosts, accounts) = (Path::new("/etc/hosts"), Path::new("/etc/passwd"));
            assert_eq!(reads(hosts, &own, false), Some(false));
            assert_eq!(reads(hosts, &own, true), Some(true));
            assert_eq!(reads(accounts, &own, true), Some(false));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

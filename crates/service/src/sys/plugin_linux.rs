//! Plugins on Linux: run under the user's account with no way to gain
//! rights, and may read their own unpacked folder; [`fence`] closes every
//! other file and the system's sockets to them, and the network to a plugin
//! that declares none. Where the system cannot close files to a program, no
//! plugin is started.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use core_protocol::message::NetworkAccess;

use crate::plugins::{Card, LaunchSpec, Launched, NOT_SIGNED_IN, Process, plugin_memory};

use fence::Fence;

const NO_LANDLOCK: &str = "Plugins are kept away from your files by Landlock, which is missing or \
                           turned off in this Linux system. It needs Linux 5.13 or later.";

/// This computer's memory in bytes; `None` when it cannot be told.
fn whole_memory() -> Option<u64> {
    // SAFETY: plain calls with constants.
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(size).ok()?)
}

/// Holds this process to that much memory of its own and leaves no copy of
/// it after a crash; safe between fork and exec. Memory shared with the
/// GPU is not counted.
fn limit(memory: u64) -> io::Result<()> {
    let to = |most: u64| libc::rlimit {
        rlim_cur: most,
        rlim_max: most,
    };
    // SAFETY: plain calls; the limits live through them.
    let done = unsafe {
        libc::setrlimit(libc::RLIMIT_DATA, &to(memory)) == 0
            && libc::setrlimit(libc::RLIMIT_CORE, &to(0)) == 0
    };
    if done {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether the system holds a plugin to its declared network access: on
/// Linux only "no network" is held.
pub(crate) fn network_enforced(network: NetworkAccess) -> bool {
    network == NetworkAccess::None
}

/// Whether there is a GPU that this account may not open now: the
/// system opens it to whoever is signed in at the screen.
pub(crate) fn card_closed() -> bool {
    closed_in(Path::new("/dev/dri"))
}

/// The same for the cards in the folder `devices`.
fn closed_in(devices: &Path) -> bool {
    let mut closed = false;
    for device in fs::read_dir(devices).into_iter().flatten().flatten() {
        if !device.file_name().to_string_lossy().starts_with("renderD") {
            continue;
        }
        match OpenOptions::new()
            .read(true)
            .write(true)
            .open(device.path())
        {
            Ok(_) => return false,
            Err(e) => closed |= e.kind() == io::ErrorKind::PermissionDenied,
        }
    }
    closed
}

pub(crate) fn launch_plugin(spec: &LaunchSpec) -> Result<Launched, String> {
    let closed = card_closed();
    if closed && spec.card == Card::Required {
        return Err(NOT_SIGNED_IN.into());
    }
    make_runnable(spec.program)?;
    let (files, theirs) = socket_pair()?;
    let their_fd = theirs.as_raw_fd();
    let worker = spec.worker;
    let memory = plugin_memory(whole_memory());
    let fence = Fence::new(
        &[spec.plugin_dir, spec.data_dir],
        spec.network != NetworkAccess::None,
    )
    .map_err(|e| format!("other files could not be closed to it: {e}"))?;
    if !fence.closes_files() {
        return Err(NO_LANDLOCK.into());
    }
    let (group, join) = Group::make(spec.folder).unzip();
    let join_fd = join.as_ref().map(AsRawFd::as_raw_fd);
    let mut cmd = Command::new(spec.program);
    cmd.arg(format!("--files-socket={their_fd}"))
        .current_dir(spec.data_dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only system calls that are safe there; it allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            // Its own group of the system's, which nothing it starts can
            // leave.
            if let Some(join) = join_fd
                && libc::write(join, c"0".as_ptr().cast(), 1) != 1
            {
                return Err(io::Error::last_os_error());
            }
            // A process group of its own, so that what it starts ends with
            // it, also where the system has no such groups.
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit(memory)?;
            if worker {
                // Below-normal priority; the fence refuses to change it.
                libc::setpriority(libc::PRIO_PROCESS, 0, WORKER_NICE);
            }
            fence.put_on()?;
            // Its end of the socket the opened images come through stays open.
            if libc::fcntl(their_fd, libc::F_SETFD, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("not started: {e}"))?;
    drop(theirs);
    Ok(Launched {
        card_closed: closed,
        ..launched(child, files, group, network_enforced(spec.network))?
    })
}

/// A group of the system's (cgroup) for one plugin and all it starts,
/// below the service's own. Dropped, everything in it is ended.
struct Group {
    dir: PathBuf,
}

impl Group {
    /// The group, and the file through which a process joins it. `None`
    /// where the system has no groups of the second version.
    fn make(name: &str) -> Option<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let own = fs::read_to_string("/proc/self/cgroup").ok()?;
        let own = own.lines().find_map(|line| line.strip_prefix("0::/"))?;
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = Path::new("/sys/fs/cgroup")
            .join(own)
            .join(format!("{name}-{}-{number}", std::process::id()));
        fs::create_dir(&dir).ok()?;
        let group = Self { dir };
        let join = OpenOptions::new()
            .write(true)
            .open(group.dir.join("cgroup.procs"))
            .ok()?;
        Some((group, join))
    }

    fn end_all(&self) {
        // Linux 5.14 and later.
        if fs::write(self.dir.join("cgroup.kill"), "1").is_ok() {
            return;
        }
        let there = fs::read_to_string(self.dir.join("cgroup.procs")).unwrap_or_default();
        for pid in there.lines().filter_map(|line| line.parse().ok()) {
            // Never 0 or below, which would mean others.
            if pid > 1 {
                // SAFETY: plain call; the process is one of this group's.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // It can be removed once all in it have ended.
        for _ in 0..200 {
            self.end_all();
            if fs::remove_dir(&self.dir).is_ok() || !self.dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// An unpacked program is a plain file until it is marked as one to run.
/// Left alone when it is already so: the installed ones are, and it may be
/// started elsewhere now.
fn make_runnable(program: &Path) -> Result<(), String> {
    let mark = || {
        if fs::metadata(program)?.permissions().mode() & 0o100 == 0 {
            fs::set_permissions(program, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    mark().map_err(|e: io::Error| format!("its program could not be made to run: {e}"))
}

/// How much lower than normal a worker's priority is.
const WORKER_NICE: libc::c_int = 10;

fn launched(
    mut child: std::process::Child,
    files: OwnedFd,
    group: Option<Group>,
    network_enforced: bool,
) -> Result<Launched, String> {
    let (Some(input), Some(output), Some(errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        return Err("CenterSearch could not connect to it".into());
    };
    Ok(Launched {
        input: Box::new(input),
        output: Box::new(output),
        errors: Box::new(errors),
        process: Box::new(Plugin {
            child,
            files,
            handed: 0,
            group,
        }),
        network_enforced,
        card_closed: false,
    })
}

/// Starts a plugin program as the service itself (tests on the host).
pub(crate) fn launch_plain(spec: &LaunchSpec) -> Result<Launched, String> {
    let (files, theirs) = socket_pair()?;
    let their_fd = theirs.as_raw_fd();
    let worker = spec.worker;
    let memory = plugin_memory(whole_memory());
    make_runnable(spec.program)?;
    let mut cmd = Command::new(spec.program);
    cmd.arg(format!("--files-socket={their_fd}"))
        .current_dir(spec.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only system calls that are safe there; it allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) != 0 || libc::fcntl(their_fd, libc::F_SETFD, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit(memory)?;
            if worker {
                libc::setpriority(libc::PRIO_PROCESS, 0, WORKER_NICE);
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("not started: {e}"))?;
    drop(theirs);
    launched(child, files, None, false)
}

/// Two connected sockets that keep each message whole: opened images go
/// through them, one message each.
fn socket_pair() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two numbers the call writes.
    let made = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    };
    if made != 0 {
        return Err(format!(
            "the connection that hands it files could not be made: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: both are new and owned by nothing else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// A plugin process, the leader of its own process group.
struct Plugin {
    child: std::process::Child,
    /// The service's end of the socket opened images go through.
    files: OwnedFd,
    /// Files handed over so far.
    handed: u64,
    group: Option<Group>,
}

impl Process for Plugin {
    fn kill(&mut self) {
        if let Ok(pid) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: plain call; the group is the plugin's own, made at its
            // start, and its leader is not yet waited for, so the number
            // has not passed to another process.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        drop(self.group.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn hand(&mut self, file: &File) -> Result<u64, String> {
        let number = self.handed + 1;
        let bytes = number.to_le_bytes();
        let mut part = libc::iovec {
            iov_base: bytes.as_ptr().cast_mut().cast(),
            iov_len: bytes.len(),
        };
        // Room for one file, kept aligned for the header.
        let mut control = [0u64; 4];
        // SAFETY: a zeroed header is valid; its pointers are set to buffers
        // that live until the call returns.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut part;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        let fd_size = size_of::<libc::c_int>() as u32;
        // SAFETY: plain arithmetic on a size.
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(fd_size) } as _;
        // SAFETY: the header points into `control`, which has room for one
        // file number; the socket and the file are open.
        let sent = unsafe {
            let header = libc::CMSG_FIRSTHDR(&msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(fd_size) as _;
            std::ptr::write_unaligned(
                libc::CMSG_DATA(header).cast::<libc::c_int>(),
                file.as_raw_fd(),
            );
            libc::sendmsg(
                self.files.as_raw_fd(),
                &msg,
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if sent != bytes.len() as isize {
            return Err(format!(
                "the image could not be handed over: {}",
                io::Error::last_os_error()
            ));
        }
        self.handed = number;
        Ok(number)
    }
}

/// Nothing is kept per plugin outside its folders.
pub(crate) fn forget_plugin(_folder: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graphics_card_is_closed_until_the_account_may_open_it() {
        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join("cards");
        let _ = fs::remove_dir_all(&dir);
        assert!(!closed_in(&dir), "no folder, no card");
        fs::create_dir_all(&dir).unwrap();
        let device = |name: &str, mode| {
            let path = dir.join(name);
            fs::write(&path, "").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        device("card0", 0o000);
        assert!(!closed_in(&dir), "only a screen");
        device("renderD128", 0o000);
        assert!(closed_in(&dir));
        device("renderD129", 0o600);
        assert!(!closed_in(&dir), "one of two is enough");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs a systemd unit that hands its group over"]
    fn what_a_plugin_started_ends_with_it_also_out_of_its_process_group() {
        let (group, join) = Group::make("cs-test").unwrap();
        let mut shell = Command::new("/bin/sh");
        shell
            .args(["-c", "setsid sleep 300 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut child = joining(&mut shell, join.as_raw_fd()).spawn().unwrap();
        let mut said = String::new();
        let out = child.stdout.take().unwrap();
        io::BufRead::read_line(&mut io::BufReader::new(out), &mut said).unwrap();
        let started = Path::new("/proc").join(said.trim());
        assert!(started.exists());
        let dir = group.dir.clone();
        drop(group);
        child.wait().unwrap();
        assert!(!dir.exists());
        // Ended; whoever took it over may not have asked after it yet.
        let state = fs::read_to_string(started.join("stat")).unwrap_or_default();
        assert!(state.is_empty() || state.contains(") Z "), "{state}");
    }

    /// Gives the child this file as number 3.
    /// In the group from its start on, as a plugin is.
    fn joining(command: &mut Command, file: i32) -> &mut Command {
        // SAFETY: only `write`, which is safe between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::write(file, c"0".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })
        }
    }
}

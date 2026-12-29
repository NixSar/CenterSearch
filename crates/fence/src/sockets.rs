//! The filter on system calls. A program opens no socket: not to the
//! system's services, whose sockets lie among the files, where neither
//! Landlock nor a network of its own holds it back, and not to the network
//! unless it may use it. It also changes nothing about files it did not open
//! to write, which Landlock leaves to the rights of the account, and does not
//! reach the account's keys, shared memory, message queues and other
//! programs, nor watch its folders.

use std::io;

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7;

/// Places in what the filter is given about a call: the call's number, the
/// processor it is made for, and the lower half of its first two values.
const NUMBER: u32 = 0;
const PROCESSOR: u32 = 4;
const FIRST: u32 = 16;
const SECOND: u32 = 24;
const THIRD: u32 = 32;

const ALLOW: libc::sock_filter = give(0x7FFF_0000);
const REFUSE: libc::sock_filter = give(0x0005_0000 | libc::EACCES as u32);
/// As a kernel without the call answers, so that an older one is used.
const UNKNOWN: libc::sock_filter = give(0x0005_0000 | libc::ENOSYS as u32);
const END_PROGRAM: libc::sock_filter = give(0x8000_0000);

const fn step(code: u16, k: u32, yes: u8, no: u8) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: yes,
        jf: no,
        k,
    }
}

/// The filter's answer.
const fn give(answer: u32) -> libc::sock_filter {
    step(0x06, answer, 0, 0)
}

/// Looks at the value at this place.
const fn look(at: u32) -> libc::sock_filter {
    step(0x20, at, 0, 0)
}

/// Passes over `yes` steps when the value is this, else over `no`.
const fn is(value: u32, yes: u8, no: u8) -> libc::sock_filter {
    step(0x15, value, yes, no)
}

/// Calls refused whatever they are given.
const REFUSED: &[libc::c_long] = &[
    // It makes sockets past this filter.
    libc::SYS_io_uring_setup,
    libc::SYS_truncate,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    FCHMODAT2,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_utimensat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    SETXATTRAT,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    REMOVEXATTRAT,
    FILE_SETATTR,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_keyctl,
    libc::SYS_shmget,
    libc::SYS_shmat,
    libc::SYS_shmctl,
    libc::SYS_msgget,
    libc::SYS_msgsnd,
    libc::SYS_msgrcv,
    libc::SYS_msgctl,
    libc::SYS_semget,
    libc::SYS_semop,
    libc::SYS_semtimedop,
    libc::SYS_semctl,
    libc::SYS_mq_open,
    libc::SYS_mq_unlink,
    libc::SYS_setpriority,
    libc::SYS_ioprio_set,
    libc::SYS_inotify_add_watch,
    libc::SYS_fanotify_mark,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chmod,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lchown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_utime,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_utimes,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_futimesat,
];
/// Newer calls have the same number on every processor.
const FCHMODAT2: libc::c_long = 452;
const SETXATTRAT: libc::c_long = 463;
const REMOVEXATTRAT: libc::c_long = 466;
/// `file_setattr`, which changes what a file is marked as.
const FILE_SETATTR: libc::c_long = 469;

/// Calls about a program, given as the first value: 0 is the one asking.
const OWN_ONLY: [libc::c_long; 5] = [
    libc::SYS_prlimit64,
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_setscheduler,
    libc::SYS_sched_setparam,
    libc::SYS_sched_setattr,
];

/// Calls that open a file, and where how to open it is given.
const OPENING: &[(libc::c_long, u32)] = &[
    (libc::SYS_openat, THIRD),
    #[cfg(target_arch = "x86_64")]
    (libc::SYS_open, SECOND),
];

pub struct Filter {
    steps: Vec<libc::sock_filter>,
}

impl Filter {
    pub fn new(network: bool) -> Self {
        // A call made for another kind of processor has other numbers.
        let mut steps = vec![look(PROCESSOR), is(ARCH, 1, 0), END_PROGRAM, look(NUMBER)];
        // The second set of numbers of 64-bit processors by Intel and AMD.
        #[cfg(target_arch = "x86_64")]
        steps.extend([step(0x35, 0x4000_0000, 0, 1), REFUSE]);
        for call in REFUSED {
            steps.extend([is(*call as u32, 0, 1), REFUSE]);
        }
        for call in OWN_ONLY {
            let own = [is(call as u32, 0, 4), look(FIRST), is(0, 1, 0)];
            steps.extend(own);
            steps.extend([REFUSE, ALLOW]);
        }
        // Opened neither to read nor to write, a file can still be emptied,
        // and Landlock asks for no right.
        for (call, how) in OPENING {
            steps.extend([is(*call as u32, 0, 5), look(*how), step(0x54, 3, 0, 0)]);
            steps.extend([is(3, 0, 1), REFUSE, ALLOW]);
        }
        // This filter cannot see how it opens.
        steps.extend([is(libc::SYS_openat2 as u32, 0, 1), UNKNOWN]);
        // Two sockets joined to each other. Of the kinds left out, one
        // could be turned to a service's socket afterwards.
        steps.extend([
            is(libc::SYS_socketpair as u32, 0, 6),
            look(SECOND),
            step(0x54, 0xF, 0, 0),
            is(libc::SOCK_STREAM as u32, 2, 0),
            is(libc::SOCK_SEQPACKET as u32, 1, 0),
            REFUSE,
            ALLOW,
        ]);
        let families: &[libc::c_int] = if network {
            // The last tells the computer's own addresses.
            &[libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK]
        } else {
            &[]
        };
        steps.extend([
            is(libc::SYS_socket as u32, 0, 2 + 2 * families.len() as u8),
            look(FIRST),
        ]);
        for family in families {
            steps.extend([is(*family as u32, 0, 1), ALLOW]);
        }
        steps.extend([REFUSE, ALLOW]);
        Self { steps }
    }

    /// See [`crate::Fence::put_on`].
    pub fn put_on(&self) -> io::Result<()> {
        let program = libc::sock_fprog {
            len: self.steps.len() as libc::c_ushort,
            filter: self.steps.as_ptr().cast_mut(),
        };
        // SAFETY: `program` and its steps live through the call, which only
        // reads them.
        let done = unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                std::ptr::from_ref(&program),
                0,
                0,
            )
        };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;
    use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};

    use super::*;

    /// Whether a thread with the filter on reaches a service's socket, has
    /// two joined sockets, two joined ones that could be turned, and an
    /// internet socket.
    fn reached(network: bool, socket: &std::path::Path) -> [bool; 4] {
        let socket = socket.to_owned();
        std::thread::spawn(move || {
            // SAFETY: plain system call with numbers.
            assert_eq!(
                unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
                0
            );
            Filter::new(network).put_on().unwrap();
            [
                UnixStream::connect(&socket).is_ok(),
                UnixStream::pair().is_ok(),
                UnixDatagram::pair().is_ok(),
                UdpSocket::bind("127.0.0.1:0").is_ok(),
            ]
        })
        .join()
        .unwrap()
    }

    #[test]
    fn a_shut_in_program_changes_nothing_about_the_accounts_files() {
        use std::os::unix::fs::PermissionsExt;
        let name = format!("cs-fence-{}.txt", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, "text").unwrap();
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let open = std::fs::File::open(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        let done = std::thread::spawn(move || {
            // SAFETY: plain system call with numbers.
            unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
            Filter::new(false).put_on().unwrap();
            // SAFETY: plain system calls without memory; plain data.
            let (watch, parent, mut limit) = unsafe {
                let limit: libc::rlimit = std::mem::zeroed();
                (libc::inotify_init1(0), libc::getppid(), limit)
            };
            let all = std::fs::Permissions::from_mode(0o777);
            // SAFETY: the names end in a zero and live through the calls; the
            // value read has its length given; 0 stands for the time now.
            unsafe {
                [
                    libc::truncate(c.as_ptr(), 0) == 0,
                    libc::chmod(c.as_ptr(), 0o777) == 0,
                    open.set_permissions(all).is_ok(),
                    libc::utimensat(libc::AT_FDCWD, c.as_ptr(), std::ptr::null(), 0) == 0,
                    libc::setxattr(c.as_ptr(), c"user.cs".as_ptr(), c"1".as_ptr().cast(), 1, 0)
                        == 0,
                    libc::syscall(libc::SYS_keyctl, 0, -4, 0) >= 0,
                    libc::open(c.as_ptr(), 3 | libc::O_TRUNC) >= 0,
                    libc::inotify_add_watch(watch, c.as_ptr(), libc::IN_MODIFY) >= 0,
                    libc::msgget(libc::IPC_PRIVATE, 0o600) >= 0,
                    libc::prlimit(parent, libc::RLIMIT_NOFILE, std::ptr::null(), &mut limit) == 0,
                    // Its own limits, and files opened as usual, stay.
                    libc::prlimit(0, libc::RLIMIT_NOFILE, std::ptr::null(), &mut limit) != 0,
                    libc::open(c.as_ptr(), libc::O_RDONLY) < 0,
                ]
            }
        })
        .join()
        .unwrap();
        let after = std::fs::metadata(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(done, [false; 12]);
        assert_eq!(after.len(), 4);
        assert_eq!(after.permissions(), before.permissions());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    }

    #[test]
    fn a_shut_in_program_reaches_no_service_and_only_a_network_it_may_use() {
        let name = format!("cs-fence-{}.sock", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let _service = UnixListener::bind(&path).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        assert_eq!(reached(false, &path), [false, true, false, false]);
        assert_eq!(reached(true, &path), [false, true, false, true]);
        std::fs::remove_file(&path).unwrap();
    }
}

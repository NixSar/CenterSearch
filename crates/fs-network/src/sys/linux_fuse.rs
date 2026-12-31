//! Mounting a FUSE file system without root: the system's `fusermount3`
//! does it and hands over the open `/dev/fuse`.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const PROGRAM: &str = "/usr/bin/fusermount3";
/// Where `fusermount3` finds the socket it answers on.
const SOCKET: &str = "_FUSE_COMMFD";
const LIMIT: Duration = Duration::from_secs(10);

/// Whether this system has FUSE.
pub(crate) fn can_mount() -> bool {
    Path::new(PROGRAM).exists() && Path::new("/dev/fuse").exists()
}

/// Mounts at the empty folder `point`, for this user alone. `ENOPKG`: this
/// system has no FUSE.
pub(crate) fn mount(point: &Path) -> io::Result<File> {
    if !can_mount() {
        return Err(io::Error::from_raw_os_error(libc::ENOPKG));
    }
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_read_timeout(Some(LIMIT))?;
    // It has to stay open in the program started.
    // SAFETY: a plain call on an open descriptor.
    let inherited = unsafe { libc::dup(theirs.as_raw_fd()) };
    if inherited < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just made, and nobody else's.
    let inherited = unsafe { OwnedFd::from_raw_fd(inherited) };
    let child = Command::new(PROGRAM)
        .args([
            "-o",
            "rw,nosuid,nodev,noexec,fsname=centersearch,subtype=centersearch",
            "--",
        ])
        .arg(point)
        .env(SOCKET, inherited.as_raw_fd().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    // Only the program holds the other end now: when it ends without an
    // answer, the wait below ends too.
    drop((inherited, theirs));
    let mut child = child?;
    let got = receive(&ours);
    let done = child.wait()?;
    match got {
        Ok(file) if done.success() => Ok(file),
        Ok(_) => Err(io::Error::from_raw_os_error(libc::EPERM)),
        Err(e) => Err(e),
    }
}

/// Ends the mount at `point`; files open on it stay so until closed.
pub(crate) fn unmount(point: &Path) {
    let _ = Command::new(PROGRAM)
        .args(["-u", "-z", "--"])
        .arg(point)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The open file that comes over the socket.
fn receive(socket: &UnixStream) -> io::Result<File> {
    let mut byte = 0u8;
    let mut part = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    // Room for one descriptor, aligned as its header has to be.
    let mut room = [0u64; 8];
    // SAFETY: a plain record; all zero is valid.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    message.msg_control = room.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&room) as _;
    // SAFETY: `message` points to memory that is writable for the lengths
    // it gives and outlives the call.
    let got =
        unsafe { libc::recvmsg(socket.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC) };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `message` was filled by the call above; the header, if there
    // is one, lies in `room`.
    unsafe {
        let head = libc::CMSG_FIRSTHDR(&raw const message);
        if got == 1
            && !head.is_null()
            && (*head).cmsg_level == libc::SOL_SOCKET
            && (*head).cmsg_type == libc::SCM_RIGHTS
        {
            let fd = libc::CMSG_DATA(head).cast::<libc::c_int>().read_unaligned();
            return Ok(File::from_raw_fd(fd));
        }
    }
    Err(io::Error::from_raw_os_error(libc::EPERM))
}

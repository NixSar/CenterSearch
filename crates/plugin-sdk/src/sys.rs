//! Taking the opened image from the service.
//!
//! On Windows the service puts a handle to the image into this process and
//! the task names it. On Linux the service sends the open file over a
//! socket this process was started with (`--files-socket=N` names it),
//! each with a number, and the task names the number.

use std::fs::File;
use std::io;

use crate::Files;

#[cfg(windows)]
pub fn files() -> Files {
    use std::os::windows::io::{FromRawHandle, RawHandle};
    Box::new(|number| {
        if number == 0 || number > isize::MAX as u64 {
            return Err(io::Error::other("no image was handed over"));
        }
        // SAFETY: the service made this handle in this process for one
        // task and names it once; nothing else here owns it.
        Ok(unsafe { File::from_raw_handle(number as usize as RawHandle) })
    })
}

#[cfg(target_os = "linux")]
pub fn files() -> Files {
    use std::os::fd::{FromRawFd, OwnedFd};
    let socket = std::env::args()
        .find_map(|arg| arg.strip_prefix("--files-socket=")?.parse::<i32>().ok())
        .filter(|fd| *fd > 2)
        // SAFETY: the service started this process with this socket open
        // and names it once; nothing else here owns it.
        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    Box::new(move |number| {
        let socket = socket
            .as_ref()
            .ok_or_else(|| io::Error::other("no image was handed over"))?;
        loop {
            // A file with a lower number belongs to a task that is over.
            let (got, file) = receive(socket)?;
            if got == number {
                return Ok(file);
            }
            if got > number {
                return Err(io::Error::other("the image was not handed over"));
            }
        }
    })
}

/// One handed file and its number.
#[cfg(target_os = "linux")]
fn receive(socket: &std::os::fd::OwnedFd) -> io::Result<(u64, File)> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut number = [0u8; 8];
    let mut part = libc::iovec {
        iov_base: number.as_mut_ptr().cast(),
        iov_len: number.len(),
    };
    // Room for one file, kept aligned for the header.
    let mut control = [0u64; 4];
    // SAFETY: a zeroed header is valid; its pointers are set below to
    // buffers that live until the call returns.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut part;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    let got = loop {
        // SAFETY: the socket is open and `msg` points to live buffers.
        let got = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if got >= 0 {
            break got;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut file = None;
    // SAFETY: the headers are read as the system wrote them into
    // `control`; each file number in them is owned by nobody else.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&msg);
        while !header.is_null() {
            let h = &*header;
            if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                let bytes = (h.cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                for i in 0..bytes / std::mem::size_of::<libc::c_int>() {
                    let handed = File::from_raw_fd(std::ptr::read_unaligned(data.add(i)));
                    file.get_or_insert(handed);
                }
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
    }
    if got as usize != number.len() {
        return Err(io::Error::other("the service closed the image channel"));
    }
    let file = file.ok_or_else(|| io::Error::other("no image came with its number"))?;
    Ok((u64::from_le_bytes(number), file))
}

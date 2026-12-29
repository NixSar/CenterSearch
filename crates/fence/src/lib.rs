//! Shuts a program in on Linux, for good: with Landlock (Linux 5.13 and
//! later) it opens nothing but the system's libraries, the GPU
//! and its own folders, and a filter on system calls (seccomp) leaves it no
//! socket to reach the system's services or the network by, and no way to
//! change the rights, times or lengths of the user's files. Files and
//! sockets opened before stay usable.
//!
//! The service puts it on plugins and on its preview program; the window's
//! preview program puts it on itself.
#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

mod landlock;
mod sockets;

use std::io;
use std::path::Path;

/// What a program may open and reach, made before its start or before it is
/// put on.
pub struct Fence {
    /// `None` where the kernel has no Landlock.
    files: Option<landlock::Files>,
    sockets: sockets::Filter,
}

impl Fence {
    /// `own`: the program's folders, which it may read and run. `network`:
    /// it may make internet sockets, and read how names are looked up and
    /// which certificates count.
    pub fn new(own: &[&Path], network: bool) -> io::Result<Self> {
        Ok(Self {
            files: landlock::Files::new(own, network)?,
            sockets: sockets::Filter::new(network),
        })
    }

    /// Whether files are closed to the program: without Landlock they are
    /// not.
    pub fn closes_files(&self) -> bool {
        self.files.is_some()
    }

    /// Shuts the calling thread in, and what it starts from then on. Safe
    /// between fork and exec: allocates nothing.
    pub fn put_on(&self) -> io::Result<()> {
        // Neither may be put on by a program that could still gain rights.
        // SAFETY: plain system call with numbers.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(files) = &self.files {
            files.put_on()?;
        }
        self.sockets.put_on()
    }
}

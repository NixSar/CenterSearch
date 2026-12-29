//! A Unix socket, and who is on the other end.
//!
//! An account's own service has its socket in the account's folder in
//! `/run/user`, where nobody else gets in. Each side checks the other with
//! the user id the kernel reports.

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::peer::PeerInfo;

use crate::{Callers, Readout};

pub(crate) fn default_name() -> io::Result<String> {
    Ok(name_for(&current_user()?))
}

pub(crate) fn name_for(user: &str) -> String {
    format!("/run/user/{user}/centersearch/tray.sock")
}

/// How long a client keeps trying while the service starts.
const CONNECT_WAIT: Duration = Duration::from_secs(2);

pub(crate) struct Conn {
    stream: UnixStream,
    /// The service's end (the other end is a tray app).
    server: bool,
    /// How long a write may make no progress before the other side counts
    /// as stuck.
    write_limit: Duration,
    /// When set, a write that has to wait gives up at once.
    abort: Option<Arc<AtomicBool>>,
}

impl Conn {
    fn new(stream: UnixStream, server: bool) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            server,
            write_limit: crate::WRITE_LIMIT,
            abort: None,
        })
    }

    pub(crate) fn set_write_limit(&mut self, limit: Duration) {
        self.write_limit = limit;
    }

    pub(crate) fn set_abort(&mut self, flag: Arc<AtomicBool>) {
        self.abort = Some(flag);
    }

    pub(crate) fn user(&self) -> io::Result<String> {
        Ok(self.credentials()?.uid.to_string())
    }

    /// The process on the other end and its user, when it connected.
    fn credentials(&self) -> io::Result<libc::ucred> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the descriptor is an open socket; `cred` and `len` are
        // valid and `len` is the size of `cred`.
        let r = unsafe {
            libc::getsockopt(
                self.stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred)
    }

    pub(crate) fn peer(&self) -> io::Result<PeerInfo> {
        let cred = self.credentials()?;
        let exe = PathBuf::from(format!("/proc/{}/exe", cred.pid));
        // The service closes its memory to other programs, and with it which
        // program it is: that stays empty, and the user id tells who it is.
        let program = match fs::read_link(&exe) {
            Ok(p) => p,
            Err(e) if self.server => return Err(e),
            Err(_) => PathBuf::new(),
        };
        Ok(PeerInfo {
            user: cred.uid.to_string(),
            program,
        })
    }

    pub(crate) fn read_ready(&mut self, buf: &mut [u8]) -> io::Result<Readout> {
        if buf.is_empty() {
            return Ok(Readout::Nothing);
        }
        loop {
            return match self.stream.read(buf) {
                Ok(0) => Ok(Readout::Closed),
                Ok(n) => Ok(Readout::Data(n)),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(Readout::Nothing),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(Readout::Closed),
                Err(e) => Err(e),
            };
        }
    }

    pub(crate) fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        let mut progress = Instant::now();
        while !data.is_empty() {
            match self.stream.write(data) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(n) => {
                    data = &data[n..];
                    progress = Instant::now();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if crate::aborted(self.abort.as_ref()) {
                        return Err(crate::stopping());
                    }
                    if progress.elapsed() >= self.write_limit {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "the other side reads nothing",
                        ));
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

pub(crate) struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub(crate) fn bind(name: &str, callers: Callers) -> io::Result<Self> {
        let path = PathBuf::from(name);
        if path.exists() {
            // A socket left by a service that stopped without cleaning up
            // is removed; one that answers belongs to a running service.
            if UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another program listens there",
                ));
            }
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        let mode = match callers {
            Callers::OwnAccount => 0o600,
            Callers::AnyAccount => 0o666,
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        Ok(Self { listener, path })
    }

    pub(crate) fn accept(&self) -> io::Result<Conn> {
        let (stream, _) = self.listener.accept()?;
        Conn::new(stream, true)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A locked file beside the socket: the system lets go of it however the
/// program ends. The file itself stays.
pub(crate) type Held = fs::File;

pub(crate) fn hold(name: &str) -> io::Result<Held> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = PathBuf::from(format!("{name}.lock"));
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(crate::taken()),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(crate) fn connect(name: &str) -> io::Result<Conn> {
    let start = Instant::now();
    loop {
        match UnixStream::connect(name) {
            Ok(s) => return Conn::new(s, false),
            Err(e)
                if start.elapsed() < CONNECT_WAIT
                    && matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
            {
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn current_user() -> io::Result<String> {
    // SAFETY: getuid has no failure case and touches no memory.
    Ok(unsafe { libc::getuid() }.to_string())
}

pub(crate) fn current_program() -> io::Result<PathBuf> {
    fs::read_link("/proc/self/exe")
}

//! The local channel between the tray app and the service.
//!
//! - Windows: a named pipe, refusing clients from other machines.
//! - Linux: a Unix socket.
//!
//! Each account's service has a channel of its own, open to that account
//! only; the access service's is open to every account of the computer.
//!
//! Either side can ask the operating system who is on the other end
//! ([`Connection::peer`]); deciding whether that is allowed is
//! core-protocol's `peer` module and the caller's job.
//!
//! Reading never blocks ([`Connection::read_ready`]), so one thread can
//! both answer requests and send notices.

mod framed;
mod sys;

use std::io;
use std::path::PathBuf;

pub use core_protocol::peer::PeerInfo;
pub use framed::Framed;

/// What one look at the channel found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readout {
    /// This many bytes were read into the buffer.
    Data(usize),
    /// Nothing waiting now.
    Nothing,
    /// The other side closed the channel.
    Closed,
}

/// One open channel, either side.
pub struct Connection {
    inner: sys::Conn,
}

impl Connection {
    /// Who is on the other end, as the operating system reports it. On the
    /// tray app's side the service's program may not be readable; it is
    /// then empty, and only the user tells who the service is.
    pub fn peer(&self) -> io::Result<PeerInfo> {
        self.inner.peer()
    }

    /// The user on the other end alone, for a program that may not read
    /// which program the other one is.
    pub fn user(&self) -> io::Result<String> {
        self.inner.user()
    }

    /// The number of the program on the other end. Another program can have it
    /// by the time it is used.
    #[cfg(windows)]
    pub fn process(&self) -> io::Result<u32> {
        self.inner.process()
    }

    /// The user who sent what was read last: also when the program that
    /// connected has handed the connection on.
    pub fn sender(&self) -> io::Result<String> {
        #[cfg(windows)]
        return self.inner.sender();
        // The system keeps who connected.
        #[cfg(not(windows))]
        self.inner.user()
    }

    /// The sign-in of the program on the other end, with which this program,
    /// of the same account, reaches what that sign-in reaches. Asked once
    /// something was read from the other end.
    #[cfg(windows)]
    pub fn sign_in(&self) -> io::Result<std::os::windows::io::OwnedHandle> {
        self.inner.sign_in()
    }

    /// Reads what is waiting, without waiting for more.
    pub fn read_ready(&mut self, buf: &mut [u8]) -> io::Result<Readout> {
        self.inner.read_ready(buf)
    }

    /// On the service's side, fails with `TimedOut` once the other side
    /// has taken nothing for the write limit ([`WRITE_LIMIT`] unless set).
    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.inner.write_all(data)
    }

    pub fn set_write_limit(&mut self, limit: std::time::Duration) {
        self.inner.set_write_limit(limit);
    }

    /// Once `flag` is set, a write that has to wait for the other side
    /// fails at once with `Interrupted` (the service sets it when it
    /// stops, so a slow tray app cannot hold the stop).
    pub fn set_abort(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.inner.set_abort(flag);
    }
}

fn aborted(flag: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>) -> bool {
    flag.is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst))
}

fn stopping() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "stopping")
}

/// How long a write on the service's side waits for the other side to take
/// anything, so a tray app that stops reading cannot hold the service.
pub const WRITE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Who may connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callers {
    /// The account that listens.
    OwnAccount,
    /// Every account of this computer.
    AnyAccount,
}

/// The service's side: waits for tray apps to connect.
pub struct Listener {
    inner: sys::Listener,
}

impl Listener {
    /// Starts listening at `name` (see [`default_name`]). Fails if another
    /// program already listens there.
    pub fn bind(name: &str, callers: Callers) -> io::Result<Self> {
        Ok(Self {
            inner: sys::Listener::bind(name, callers)?,
        })
    }

    /// Waits for the next connection.
    pub fn accept(&self) -> io::Result<Connection> {
        Ok(Connection {
            inner: self.inner.accept()?,
        })
    }

    /// Makes a waiting [`Self::accept`] return, so the listening thread
    /// can see it is to stop.
    pub fn wake(name: &str) {
        let _ = connect(name);
    }
}

/// Kept by the one service of a channel from before it changes anything
/// until it has ended.
pub struct Held {
    _inner: sys::Held,
}

/// Takes the channel `name` for this program. Fails when another service
/// has it. The tray app sees nothing of it: [`Listener::bind`] opens the
/// channel.
pub fn hold(name: &str) -> io::Result<Held> {
    Ok(Held {
        _inner: sys::hold(name)?,
    })
}

/// Whether a service has the channel `name`; nothing is changed by asking.
#[cfg(windows)]
pub fn is_held(name: &str) -> io::Result<bool> {
    sys::is_held(name)
}

fn taken() -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        "a CenterSearch service is already running",
    )
}

/// The tray app's side: connects to the service.
pub fn connect(name: &str) -> io::Result<Connection> {
    Ok(Connection {
        inner: sys::connect(name)?,
    })
}

/// Where the service of the account running this program listens in a
/// release. On Windows a file of the account ([`name_in`]).
pub fn default_name() -> io::Result<String> {
    sys::default_name()
}

/// The name of the channel of the account whose own folder for programs'
/// data is `local_data`: a file. Every account may take the name of a pipe
/// before its owner does, so the service makes one with a random name at each
/// start and writes it into this file, which it holds until it ends.
#[cfg(windows)]
pub fn name_in(local_data: &std::path::Path) -> String {
    sys::name_in(local_data)
}

/// The user running this program: Windows security id (`S-1-5-21-...`) or
/// Linux numeric user id.
pub fn current_user() -> io::Result<String> {
    sys::current_user()
}

/// The security id of the Windows system account, which the access service
/// runs as.
#[cfg(windows)]
pub const SYSTEM_USER: &str = sys::SYSTEM_USER;

/// This program's own file, in the form [`Connection::peer`] reports
/// programs.
pub fn current_program() -> io::Result<PathBuf> {
    sys::current_program()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_service_that_is_named_by_a_file_gets_a_new_pipe_each_time() {
        let folder = format!("cs-named-{}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        let name = name_in(&folder);
        assert!(!is_held(&name).unwrap(), "nothing is there");
        assert!(connect(&name).is_err());

        let pipe = || std::fs::read_to_string(&name).unwrap();
        let held = hold(&name).unwrap();
        let first = pipe();
        assert!(is_held(&name).unwrap());
        assert_eq!(hold(&name).err().unwrap().kind(), io::ErrorKind::AddrInUse);
        let listener = Listener::bind(&name, Callers::OwnAccount).unwrap();
        // The window looks at whose pipe it is first, then connects again.
        let there = name.clone();
        let window = std::thread::spawn(move || connect(&there).unwrap());
        drop(listener.accept().unwrap());
        let service = listener.accept().unwrap();
        let window = window.join().unwrap();
        assert_eq!(window.user().unwrap(), current_user().unwrap());
        assert_eq!(service.user().unwrap(), current_user().unwrap());
        drop((window, service, listener, held));

        assert!(!is_held(&name).unwrap(), "it ended");
        // Its old name taken by another program holds up nothing.
        let _other = Listener::bind(&first, Callers::AnyAccount).unwrap();
        let held = hold(&name).unwrap();
        assert_ne!(pipe(), first);
        drop(Listener::bind(&name, Callers::OwnAccount).unwrap());
        drop(held);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn each_account_has_a_channel_of_its_own() {
        let me = current_user().unwrap();
        assert!(default_name().unwrap().contains(&me));
        assert_ne!(sys::name_for("S-1-5-21-1"), sys::name_for("S-1-5-21-2"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_channel_is_open_to_its_account_or_to_all() {
        use std::os::unix::fs::PermissionsExt;
        let file = format!("cs-callers-{}", std::process::id());
        let name = std::env::temp_dir().join(file).display().to_string();
        for (callers, mode) in [(Callers::OwnAccount, 0o600), (Callers::AnyAccount, 0o666)] {
            let listener = Listener::bind(&name, callers).unwrap();
            let is = std::fs::metadata(&name).unwrap().permissions().mode();
            assert_eq!(is & 0o777, mode);
            drop(listener);
        }
    }

    #[test]
    fn one_service_at_a_time_holds_a_channel() {
        let id = std::process::id();
        let name = if cfg!(windows) {
            format!(r"\\.\pipe\CenterSearch-test-hold-{id}")
        } else {
            let file = format!("cs-hold-{id}");
            std::env::temp_dir().join(file).display().to_string()
        };
        let held = hold(&name).unwrap();
        let refused = hold(&name).err().expect("held already");
        assert_eq!(refused.kind(), io::ErrorKind::AddrInUse);
        // The channel itself is still there to be opened.
        drop(Listener::bind(&name, Callers::OwnAccount).unwrap());
        drop(held);
        drop(hold(&name).unwrap());
        #[cfg(target_os = "linux")]
        std::fs::remove_file(format!("{name}.lock")).unwrap();
    }
}

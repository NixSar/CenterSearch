//! Linux: the tray process and the window process. On Wayland a window
//! cannot be hidden, so the window is a process of its own that the tray
//! process starts to show it and that ends to hide it. The tray process
//! tells a running window what to do through a socket in the user's
//! runtime folder, which only the user can reach.

use std::io;

/// What the tray process asks of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// In front: hide (end). Otherwise come to the front with the search box.
    Toggle,
    /// Come to the front with the search box.
    Search,
    /// Come to the front with Settings.
    Settings,
    /// End the program.
    Quit,
}

impl Command {
    pub fn as_str(self) -> &'static str {
        match self {
            Command::Toggle => "toggle",
            Command::Search => "search",
            Command::Settings => "settings",
            Command::Quit => "quit",
        }
    }

    pub fn parse(text: &str) -> Option<Command> {
        Some(match text.trim() {
            "toggle" => Command::Toggle,
            "search" => Command::Search,
            "settings" => Command::Settings,
            "quit" => Command::Quit,
            _ => return None,
        })
    }
}

/// The longest message read.
const MAX: usize = 16;

/// Reads one command from a connection.
pub fn read(mut from: impl io::Read) -> Option<Command> {
    let mut buf = [0u8; MAX];
    let mut n = 0;
    while n < MAX {
        match from.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    Command::parse(std::str::from_utf8(&buf[..n]).ok()?)
}

#[cfg(not(windows))]
pub use imp::{finish, finishing, listen, runtime_file, send, socket_path};

#[cfg(not(windows))]
mod imp {
    use std::io::{self, Write};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    use super::{Command, read};

    /// `/run/user/<uid>/centersearch-window`.
    pub fn socket_path() -> io::Result<PathBuf> {
        runtime_file("centersearch-window")
    }

    /// `/run/user/<uid>/<name>`: the runtime folder is the user's own and
    /// closed to others.
    pub fn runtime_file(name: &str) -> io::Result<PathBuf> {
        let uid = std::fs::metadata("/proc/self")?.uid();
        let folder = PathBuf::from(format!("/run/user/{uid}"));
        if std::fs::metadata(&folder)?.uid() != uid {
            return Err(io::Error::other("the runtime folder is not the user's"));
        }
        Ok(folder.join(name))
    }

    /// Names the window process that has no window any more and only
    /// finishes its work.
    fn finishing_file(process: u32) -> io::Result<PathBuf> {
        runtime_file(&format!("centersearch-finishing-{process}"))
    }

    /// Whether the window process with this id only finishes its work: the
    /// tray process then starts another for the window.
    pub fn finishing(process: u32) -> bool {
        finishing_file(process).is_ok_and(|f| f.exists())
    }

    /// Called by the window process once its window is gone: runs `work`
    /// with the socket at `path` given up, so another window can listen.
    pub fn finish(path: &Path, work: impl FnOnce()) {
        let _ = std::fs::remove_file(path);
        let marker = finishing_file(std::process::id());
        if let Ok(m) = &marker {
            let _ = std::fs::write(m, b"");
        }
        work();
        if let Ok(m) = &marker {
            let _ = std::fs::remove_file(m);
        }
    }

    /// Sends `command` to the window listening at `path`. `Ok(false)` when
    /// no window listens there.
    pub fn send(path: &Path, command: Command) -> io::Result<bool> {
        let mut stream = match UnixStream::connect(path) {
            Ok(s) => s,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        stream.write_all(command.as_str().as_bytes())?;
        Ok(true)
    }

    /// Listens at `path` on a thread of its own and calls `on` for each
    /// command. A socket left by a window that ended is replaced.
    pub fn listen(path: &Path, on: impl Fn(Command) + Send + 'static) -> io::Result<()> {
        // Left by an ended process that had this one's id.
        let _ = finishing_file(std::process::id()).and_then(std::fs::remove_file);
        let listener = match UnixListener::bind(path) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if UnixStream::connect(path).is_ok() {
                    return Err(io::Error::other("another window listens already"));
                }
                std::fs::remove_file(path)?;
                UnixListener::bind(path)?
            }
            Err(e) => return Err(e),
        };
        std::thread::Builder::new()
            .name("window-link".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if let Some(c) = read(stream) {
                        on(c);
                    }
                }
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_read_back() {
        for c in [
            Command::Toggle,
            Command::Search,
            Command::Settings,
            Command::Quit,
        ] {
            assert_eq!(Command::parse(c.as_str()), Some(c));
            assert_eq!(read(c.as_str().as_bytes()), Some(c));
        }
        assert_eq!(Command::parse("delete"), None);
        assert_eq!(read(&b"toggle-and-more-than-sixteen"[..]), None);
        assert_eq!(read(&[0xffu8, 0xfe][..]), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn window_hears_the_tray() {
        use std::sync::mpsc;
        use std::time::Duration;

        let path = socket_path()
            .unwrap()
            .with_file_name(format!("centersearch-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(!send(&path, Command::Search).unwrap(), "no window yet");
        let (tx, rx) = mpsc::channel();
        listen(&path, move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        assert!(send(&path, Command::Settings).unwrap());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Command::Settings
        );
        assert!(listen(&path, |_| {}).is_err(), "only one window listens");
        let me = std::process::id();
        assert!(!finishing(me));
        finish(&path, || {
            assert!(finishing(me));
            assert!(!send(&path, Command::Search).unwrap(), "given up");
            listen(&path.with_extension("next"), |_| {}).unwrap();
        });
        assert!(!finishing(me));
        let _ = std::fs::remove_file(path.with_extension("next"));
        let _ = std::fs::remove_file(&path);
    }
}

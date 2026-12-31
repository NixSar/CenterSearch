//! Files that are elsewhere, shown to every program of the user as files in
//! a folder of this computer, for reading only, through FUSE. Nothing of
//! them is fetched before a program reads it.

use std::fs;
use std::io;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{collections::HashMap, thread};

use crate::smb::change::Space;
use crate::smb::fuse::{self, Ask, Names, Owner, Question};
use crate::smb::nodes::{Nodes, inside};
use crate::smb::share::{EPOCH, FOLDER, Found};
use crate::{sys, system_mounts};

/// A file or folder as it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
}

/// What is shown. A path has `/` between its names and none at the start;
/// the shown folder itself is the empty one. Several threads ask at once.
pub trait Files: Send + Sync {
    fn look(&self, path: &str) -> io::Result<Entry>;
    fn list(&self, path: &str) -> io::Result<Vec<Entry>>;
    fn open(&self, path: &str) -> io::Result<Box<dyn Content>>;
}

/// An open file. It is closed when this is dropped.
pub trait Content: Send {
    /// The bytes from `at` on: `len` of them, fewer only at the file's end.
    fn read(&mut self, at: u64, len: u32) -> io::Result<Vec<u8>>;
}

/// A read from an open file, to be answered.
struct Wanted {
    unique: u64,
    at: u64,
    len: u32,
}

struct Shared {
    device: fs::File,
    owner: Owner,
    files: Arc<dyn Files>,
    nodes: Mutex<Nodes>,
    /// The numbers of open files and folders.
    last: AtomicU64,
    /// The open files, each with a thread of its own that reads it.
    open: Mutex<HashMap<u64, Sender<Wanted>>>,
    folders: Mutex<HashMap<u64, Arc<Vec<Found>>>>,
}

/// The folder the files are shown in, until this is dropped.
pub struct Shown(PathBuf);

/// Where the files of paired computers are shown.
pub fn paired_dir() -> PathBuf {
    let (user, _) = sys::this_user();
    format!("/run/user/{user}/centersearch/paired").into()
}

/// Whether this system can show files so: it has the package fuse3.
pub fn is_possible() -> bool {
    sys::can_mount()
}

impl Shown {
    pub fn start(point: &Path, files: Arc<dyn Files>) -> io::Result<Self> {
        end(point);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(point)?;
        let device = sys::mount(point)?;
        let shown = Self(point.to_owned());
        let (user, group) = sys::this_user();
        let owner = Owner {
            user,
            group,
            // A copy takes the rights over: those of any new file.
            all_read: true,
        };
        let shared = Arc::new(Shared {
            device,
            owner,
            files,
            nodes: Mutex::default(),
            last: AtomicU64::new(1),
            open: Mutex::default(),
            folders: Mutex::default(),
        });
        thread::Builder::new()
            .name("shown files".into())
            .spawn(move || shared.answer_all())?;
        Ok(shown)
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        sys::unmount(&self.0);
        let _ = fs::remove_dir(&self.0);
    }
}

/// Takes away the folder that a program which ended suddenly left at `point`.
pub fn end(point: &Path) {
    let left = |m: &crate::Mount| Path::new(&m.point) == point;
    if system_mounts().iter().any(left) {
        sys::unmount(point);
        let _ = fs::remove_dir(point);
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

fn code(e: &io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

fn found(e: &Entry) -> Found {
    let since = i128::from(e.modified) * 10_000_000 + i128::from(EPOCH);
    let time = since.clamp(i128::from(EPOCH), i128::from(u64::MAX)) as u64;
    Found {
        name: e.name.clone(),
        size: e.size,
        created: time,
        accessed: time,
        written: time,
        changed: time,
        attributes: if e.folder { FOLDER } else { 0 },
        link: false,
    }
}

impl Shared {
    fn answer(&self, unique: u64, done: Result<&[u8], i32>) {
        // It fails when nobody waits for the answer any more.
        let _ = (&self.device).write(&fuse::answer(unique, done));
    }

    fn number(&self) -> u64 {
        self.last.fetch_add(1, Ordering::Relaxed)
    }

    /// Answers every question until the folder is unmounted.
    fn answer_all(self: Arc<Self>) {
        let mut room = vec![0; fuse::ROOM];
        loop {
            match (&self.device).read(&mut room) {
                Ok(0) => break,
                Ok(len) => {
                    if let Some(q) = fuse::question(&room[..len], Names::Any) {
                        self.pass(q);
                    }
                }
                Err(e) => match e.raw_os_error() {
                    // Taken back before it was read.
                    Some(libc::EINTR | libc::EAGAIN | libc::ENOENT) => {}
                    _ => break,
                },
            }
        }
        // Their threads end with the last of them gone.
        lock(&self.open).clear();
    }

    /// Answers what is known here at once, and the rest on a thread of its
    /// own: another computer may take long.
    fn pass(self: &Arc<Self>, q: Question) {
        let Question { unique, node, ask } = q;
        let known = match &ask {
            Ask::Forget(given) => {
                let mut nodes = lock(&self.nodes);
                given
                    .iter()
                    .for_each(|(node, times)| nodes.forget(*node, *times));
                return;
            }
            Ask::Ignored => return,
            Ask::Begin {
                major,
                minor,
                ahead,
                flags,
            } => {
                // Without reads side by side: a file comes from its start to
                // its end.
                let told = fuse::begin(*major, *minor, *ahead, *flags & !1);
                Some(told.ok_or(libc::EPROTO))
            }
            Ask::Unknown => Some(Err(libc::ENOSYS)),
            Ask::OddName => Some(Err(libc::ENOENT)),
            Ask::Read { file, at, len } => {
                let wanted = Wanted {
                    unique,
                    at: *at,
                    len: *len,
                };
                let sent = lock(&self.open)
                    .get(file)
                    .is_some_and(|reader| reader.send(wanted).is_ok());
                if sent {
                    return;
                }
                Some(Err(libc::EBADF))
            }
            Ask::Close(file) => {
                lock(&self.open).remove(file);
                Some(Ok(Vec::new()))
            }
            Ask::CloseFolder(file) => {
                lock(&self.folders).remove(file);
                Some(Ok(Vec::new()))
            }
            Ask::Flush(_) => Some(Ok(Vec::new())),
            Ask::Space => Some(Ok(fuse::space(Space::default()))),
            Ask::Open { flags } if *flags as i32 & (libc::O_ACCMODE | libc::O_TRUNC) != 0 => {
                Some(Err(libc::EROFS))
            }
            Ask::Look(_) | Ask::Details | Ask::Open { .. } | Ask::OpenFolder | Ask::List { .. } => {
                None
            }
            _ => Some(Err(libc::EROFS)),
        };
        if let Some(known) = known {
            return self.answer(unique, known.as_deref().map_err(|code| *code));
        }
        let Some(path) = lock(&self.nodes).path(node).map(str::to_owned) else {
            return self.answer(unique, Err(libc::ESTALE));
        };
        let own = Arc::clone(self);
        let asked = thread::Builder::new()
            .name("shown file".into())
            .spawn(move || {
                let done = own.done(node, &path, &ask);
                own.answer(unique, done.as_deref().map_err(code));
            });
        if asked.is_err() {
            self.answer(unique, Err(libc::EAGAIN));
        }
    }

    fn look(&self, path: &str) -> io::Result<Found> {
        if path.is_empty() {
            return Ok(Found {
                attributes: FOLDER,
                ..Found::default()
            });
        }
        self.files.look(path).map(|e| found(&e))
    }

    fn done(self: &Arc<Self>, node: u64, path: &str, ask: &Ask) -> io::Result<Vec<u8>> {
        match ask {
            Ask::Look(name) => {
                let path = inside(path, name);
                let found = self.look(&path)?;
                let node = lock(&self.nodes).give(&path, found.attributes & FOLDER != 0);
                Ok(fuse::entry(node, &found, self.owner))
            }
            Ask::Details => Ok(fuse::details(node, &self.look(path)?, self.owner)),
            Ask::Open { .. } => {
                let content = self.files.open(path)?;
                let (send, wanted) = channel();
                let own = Arc::clone(self);
                thread::Builder::new()
                    .name("shown content".into())
                    .spawn(move || own.read_from(content, &wanted))?;
                let number = self.number();
                lock(&self.open).insert(number, send);
                Ok(fuse::opened(number))
            }
            Ask::OpenFolder => {
                let listed = self.files.list(path)?.iter().map(found).collect();
                let number = self.number();
                lock(&self.folders).insert(number, Arc::new(listed));
                Ok(fuse::opened(number))
            }
            Ask::List {
                file,
                from,
                room,
                full,
            } => {
                let listed = lock(&self.folders).get(file).cloned();
                let listed = listed.ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))?;
                let mut nodes = lock(&self.nodes);
                Ok(fuse::lines(
                    &mut nodes, self.owner, path, &listed, *from, *room, *full,
                ))
            }
            _ => Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        }
    }

    /// Answers the reads of one open file until it is closed.
    fn read_from(&self, mut content: Box<dyn Content>, wanted: &Receiver<Wanted>) {
        for Wanted { unique, at, len } in wanted {
            let bytes = content.read(at, len);
            self.answer(unique, bytes.as_deref().map_err(code));
        }
    }
}

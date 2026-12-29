//! What the kernel asks about one connected share, answered in turn on a
//! thread of its own: a server that does not answer holds up nothing else.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use super::change::Make;
use super::fuse::{self, Ask, Set};
use super::share::{FOLDER, FileId, Found, Share, now};
use super::tree::Shared;

/// After this long without a question the server may have hung up.
const IDLE: Duration = Duration::from_secs(60);
/// How long a server that is away is left alone.
const PAUSE: Duration = Duration::from_secs(5);

/// The numbers of open files and folders.
static FILES: AtomicU64 = AtomicU64::new(1);

/// Connects the share again.
pub type Connect = Box<dyn Fn() -> io::Result<Share> + Send>;

pub struct Job {
    pub unique: u64,
    pub node: u64,
    /// What it is about: `server/share/folder/file`.
    pub path: String,
    /// The new path of what is renamed.
    pub to: String,
    pub ask: Ask,
}

struct Open {
    id: FileId,
    path: String,
    write: bool,
    /// The connection it is open on.
    of: u64,
}

pub struct Worker {
    shared: Arc<Shared>,
    connect: Connect,
    share: Option<Share>,
    /// Counts the connections.
    count: u64,
    used: Instant,
    failed: Option<Instant>,
    files: HashMap<u64, Open>,
    folders: HashMap<u64, Vec<Found>>,
}

/// The path on the share, with `\` between the names.
fn on_share(path: &str) -> String {
    let inner = path.splitn(3, '/').nth(2).unwrap_or_default();
    inner.replace('/', "\\")
}

fn code(e: &io::Error) -> i32 {
    match e.raw_os_error() {
        // Of no use to other programs.
        Some(libc::EKEYREJECTED) => libc::EACCES,
        Some(code) => code,
        None => libc::EIO,
    }
}

fn is_folder(f: &Found) -> bool {
    f.attributes & FOLDER != 0 && !f.link
}

impl Worker {
    pub fn new(shared: Arc<Shared>, connect: Connect, share: Share) -> Self {
        Self {
            shared,
            connect,
            share: Some(share),
            count: 0,
            used: Instant::now(),
            failed: None,
            files: HashMap::new(),
            folders: HashMap::new(),
        }
    }

    /// Answers until the share is disconnected.
    pub fn run(mut self, jobs: &Receiver<Job>) {
        for job in jobs {
            let done = self.done(&job);
            self.used = Instant::now();
            let done = done.as_deref().map_err(code);
            self.shared.answer(job.unique, done);
        }
    }

    /// The share, connected again where that is needed.
    fn share(&mut self) -> io::Result<&mut Share> {
        let idle = self.used.elapsed() > IDLE;
        self.used = Instant::now();
        if let Some(share) = &mut self.share
            && (share.is_dead() || idle && !share.answers())
        {
            self.share = None;
        }
        if self.share.is_none() {
            if self.failed.is_some_and(|f| f.elapsed() < PAUSE) {
                return Err(io::Error::from_raw_os_error(libc::ENOTCONN));
            }
            let new = (self.connect)();
            self.failed = new.is_err().then(Instant::now);
            self.share = Some(new?);
            self.count += 1;
        }
        self.share
            .as_mut()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOTCONN))
    }

    fn done(&mut self, job: &Job) -> io::Result<Vec<u8>> {
        let path = on_share(&job.path);
        match &job.ask {
            Ask::Look(_) => {
                let found = self.share()?.look(&path)?;
                Ok(self.entry(&job.path, &found))
            }
            Ask::Details => {
                let found = self.share()?.look(&path)?;
                Ok(fuse::details(job.node, &found, self.shared.owner))
            }
            Ask::Set(to) => {
                self.set(&path, to)?;
                let found = self.share()?.look(&path)?;
                Ok(fuse::details(job.node, &found, self.shared.owner))
            }
            Ask::MakeFolder(_) => {
                let found = self.share()?.make_folder(&path)?;
                Ok(self.entry(&job.path, &found))
            }
            Ask::Delete { folder, .. } => {
                self.share()?.delete(&path, *folder)?;
                self.shared.nodes().gone(&job.path);
                Ok(Vec::new())
            }
            Ask::Rename { replace, .. } => {
                self.share()?.rename(&path, &on_share(&job.to), *replace)?;
                self.shared.nodes().renamed(&job.path, &job.to);
                for open in self.files.values_mut() {
                    if super::nodes::is_in(&open.path, &job.path) {
                        open.path = format!("{}{}", job.to, &open.path[job.path.len()..]);
                    }
                }
                Ok(Vec::new())
            }
            Ask::Open { flags } => {
                let flags = *flags as i32;
                let write = flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0;
                let share = self.share()?;
                let (id, _) = if !write {
                    share.open(&path, Some(false))?
                } else if flags & libc::O_TRUNC != 0 {
                    share.open_to_write(&path, Make::Empty)?
                } else {
                    share.open_to_write(&path, Make::Open)?
                };
                Ok(fuse::opened(self.keep(id, &job.path, write)))
            }
            Ask::Create { flags, .. } => {
                let flags = *flags as i32;
                let make = if flags & libc::O_EXCL != 0 {
                    Make::New
                } else if flags & libc::O_TRUNC != 0 {
                    Make::Fresh
                } else {
                    Make::Either
                };
                let (id, found) = self.share()?.open_to_write(&path, make)?;
                let mut out = self.entry(&job.path, &found);
                out.extend(fuse::opened(self.keep(id, &job.path, true)));
                Ok(out)
            }
            Ask::Read { file, at, len } => {
                let (share, id) = self.file(*file)?;
                share.read(&id, *at, *len)
            }
            Ask::Write { file, at, data } => {
                let (share, id) = self.file(*file)?;
                let taken = share.write(&id, *at, data)?;
                Ok([taken.to_le_bytes(), [0; 4]].concat())
            }
            Ask::Flush(file) => {
                let (share, id) = self.file(*file)?;
                share.flush(&id).map(|()| Vec::new())
            }
            Ask::Close(file) => {
                if let Some(open) = self.files.remove(file)
                    && open.of == self.count
                    && let Some(share) = &mut self.share
                    && !share.is_dead()
                {
                    share.close(&open.id)?;
                }
                Ok(Vec::new())
            }
            Ask::OpenFolder => {
                let found = self.share()?.list(&path)?;
                let number = FILES.fetch_add(1, Ordering::Relaxed);
                self.folders.insert(number, found);
                Ok(fuse::opened(number))
            }
            Ask::List {
                file,
                from,
                room,
                full,
            } => {
                let found = self.folders.get(file);
                let found = found.ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))?;
                Ok(self.shared.lines(&job.path, found, *from, *room, *full))
            }
            Ask::CloseFolder(file) => {
                self.folders.remove(file);
                Ok(Vec::new())
            }
            Ask::Space => self.share()?.space(&path).map(fuse::space),
            _ => Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        }
    }

    fn entry(&self, path: &str, found: &Found) -> Vec<u8> {
        let node = self.shared.nodes().give(path, is_folder(found));
        fuse::entry(node, found, self.shared.owner)
    }

    fn keep(&mut self, id: FileId, path: &str, write: bool) -> u64 {
        let number = FILES.fetch_add(1, Ordering::Relaxed);
        let open = Open {
            id,
            path: path.to_owned(),
            write,
            of: self.count,
        };
        self.files.insert(number, open);
        number
    }

    fn set(&mut self, path: &str, to: &Set) -> io::Result<()> {
        let share = self.share()?;
        if let Some(size) = to.size {
            let (file, _) = share.open_to_write(path, Make::Open)?;
            let done = share.set_length(&file, size);
            if !share.is_dead() {
                share.close(&file)?;
            }
            done?;
        }
        let read = if to.now_read { Some(now()) } else { to.read };
        let written = if to.now_written {
            Some(now())
        } else {
            to.written
        };
        if read.is_some() || written.is_some() {
            share.set_times(path, read, written)?;
        }
        Ok(())
    }

    /// An open file on the present connection. One open for writing is not
    /// opened again: another may have changed the file meanwhile.
    fn file(&mut self, number: u64) -> io::Result<(&mut Share, FileId)> {
        self.share()?;
        let count = self.count;
        let lost = || io::Error::from_raw_os_error(libc::EIO);
        let open = self.files.get_mut(&number).ok_or_else(lost)?;
        let share = self.share.as_mut().ok_or_else(lost)?;
        if open.of != count {
            if open.write {
                return Err(lost());
            }
            open.id = share.open(&on_share(&open.path), Some(false))?.0;
            open.of = count;
        }
        Ok((share, open.id))
    }
}

//! Copies files of paired computers here. The service passes on what the
//! other computer sends; this program writes the files, with the user's own
//! rights. A copy gets its name once every check has passed.

mod free;
pub mod names;
pub mod unfinished_files;

use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use channel::Framed;
use core_protocol::message::{
    FileAsk, FileReply, MAX_FILE_PIECE, OPENED_FOLDER, ResultRow, RowOpen, ServiceReply,
    TrayRequest,
};
use sha2::{Digest, Sha256};

use crate::{format, link, model, unfinished};
use unfinished_files::UnfinishedFiles;

pub const NOT_ALLOWED: &str = "That computer does not allow copying files. Turn on \"Allow copying \
     files\" for this computer in Settings > Network there.";
pub const FOLDER: &str = "Only files are copied, not folders.";
pub const TOO_LONG: &str = "The name or path of this file is too long to copy it.";
pub const PROGRAM: &str = "Programs and scripts are not opened from another computer. Copy the \
     file to a folder instead.";
const DAMAGED: &str = "The copy is not the same as the file on that computer. Copy it again.";
const LOST: &str = "The connection to the CenterSearch service was lost. Copy the file again.";

/// How long a computer that does not answer is asked again.
const PATIENCE: Duration = Duration::from_secs(30);
/// Between two of those questions.
const PAUSE: Duration = Duration::from_millis(500);
/// How long the service may take to pass on an answer: longer than it gives
/// the other computer.
const ANSWER: Duration = Duration::from_secs(20);

/// A number nobody guesses and no two copies share.
fn random() -> u64 {
    std::hash::RandomState::new().build_hasher().finish()
}

/// A file to copy.
#[derive(Debug, Clone)]
pub struct Item {
    pub machine: String,
    pub path: String,
    pub name: String,
    /// Why it cannot be copied, known before that computer is asked.
    pub refused: Option<&'static str>,
}

impl Item {
    pub fn of(machine: &str, row: &ResultRow) -> Self {
        Self {
            machine: machine.to_owned(),
            path: model::full_path(row),
            name: row.name.clone(),
            refused: not_copied(row),
        }
    }
}

/// Why the file of a row cannot be copied; `None` when it can.
pub fn not_copied(row: &ResultRow) -> Option<&'static str> {
    if row.is_dir {
        Some(FOLDER)
    } else if row.cut {
        Some(TOO_LONG)
    } else if row.open == RowOpen::Copy {
        None
    } else {
        Some(NOT_ALLOWED)
    }
}

/// Where the copies go.
#[derive(Debug, Clone)]
pub enum Goal {
    Folder(PathBuf),
    /// Into a folder of CenterSearch's own in this one, to be opened there.
    Open(PathBuf),
}

/// How far the copying is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub name: String,
    /// Which file it is, from 1, and of how many.
    pub number: usize,
    pub of: usize,
    pub done: u64,
    pub size: u64,
}

/// What came of it.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The files not copied, by name, and why.
    pub failed: Vec<(String, String)>,
    /// The file to open.
    pub open: Option<PathBuf>,
}

/// Copying in the background.
pub struct Copying {
    /// The files are to be opened.
    pub opens: bool,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    outcome: Receiver<Outcome>,
}

impl Copying {
    /// `wake` is called when there is something new to show.
    pub fn start(
        items: Vec<Item>,
        goal: Goal,
        unfinished_files: UnfinishedFiles,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, outcome) = mpsc::channel();
        let copying = Self {
            opens: matches!(goal, Goal::Open(_)),
            progress: progress.clone(),
            cancel: cancel.clone(),
            outcome,
        };
        let work = unfinished::begin();
        thread::Builder::new()
            .name("copying".into())
            .spawn(move || {
                let _work = work;
                let show = |p: &Progress| {
                    *progress.lock().unwrap_or_else(PoisonError::into_inner) = p.clone();
                    wake();
                };
                let copier = Copier {
                    unfinished_files,
                    cancel: &cancel,
                    show: &show,
                    patience: PATIENCE,
                    pause: PAUSE,
                    free: free::bytes,
                    write: |file, bytes| file.write_all(bytes),
                };
                let source = |item: &Item| Service::new(&item.machine, cancel.clone());
                let _ = send.send(copier.run(&items, &goal, source));
                wake();
            })?;
        Ok(copying)
    }

    pub fn progress(&self) -> Progress {
        self.progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// What came of it, once it is over.
    pub fn outcome(&self) -> Option<Outcome> {
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Outcome::default()),
        }
    }
}

/// The line about the copying: "Copying plan.pdf: 12 MB of 2 GB (file 1 of
/// 3)".
pub fn line(p: &Progress, opens: bool) -> String {
    let what = if opens { "Opening" } else { "Copying" };
    let mut line = format!("{what} {}", p.name);
    if p.size > 0 {
        line += &format!(": {} of {}", format::size(p.done), format::size(p.size));
    }
    if p.of > 1 {
        line += &format!(" (file {} of {})", p.number, p.of);
    }
    line
}

/// The other computer, asked about one copy.
trait Source {
    fn ask(&mut self, ask: FileAsk) -> FileReply;
}

/// Through the service, over a connection of its own: when it closes, the
/// service tells the other computer that the copy is over.
struct Service {
    link: Option<Framed<ServiceReply>>,
    machine: String,
    copy: u64,
    last_id: u64,
    cancel: Arc<AtomicBool>,
}

impl Service {
    fn new(machine: &str, cancel: Arc<AtomicBool>) -> Self {
        Self {
            link: None,
            machine: machine.to_owned(),
            copy: random(),
            last_id: 0,
            cancel,
        }
    }

    /// The answer; an error when the service is not there or gave none.
    fn answer(&mut self, ask: FileAsk) -> Result<FileReply, String> {
        let mut link = match self.link.take() {
            Some(link) => link,
            None => link::connect(&link::service_name())?,
        };
        self.last_id += 1;
        let request = TrayRequest::File {
            id: self.last_id,
            machine: self.machine.clone(),
            copy: self.copy,
            ask,
        };
        let lost = |_| LOST.to_owned();
        link.send(&request).map_err(lost)?;
        let start = Instant::now();
        while !self.cancel.load(Ordering::SeqCst) && start.elapsed() < ANSWER {
            match link.poll().map_err(lost)? {
                Some(ServiceReply::File { id, reply }) if id == self.last_id => {
                    self.link = Some(link);
                    return Ok(reply);
                }
                Some(_) => {}
                None if link.is_closed() => break,
                None => thread::sleep(Duration::from_millis(1)),
            }
        }
        Err(LOST.to_owned())
    }
}

impl Source for Service {
    fn ask(&mut self, ask: FileAsk) -> FileReply {
        self.answer(ask).unwrap_or_else(FileReply::NoAnswer)
    }
}

/// Why a file is not copied.
#[derive(Debug, PartialEq, Eq)]
enum Failed {
    Cancelled,
    /// For the user.
    Why(String),
}

fn why(text: &str) -> Failed {
    Failed::Why(text.to_owned())
}

struct Copier<'a> {
    unfinished_files: UnfinishedFiles,
    cancel: &'a AtomicBool,
    show: &'a dyn Fn(&Progress),
    patience: Duration,
    pause: Duration,
    free: fn(&Path) -> io::Result<u64>,
    write: fn(&mut File, &[u8]) -> io::Result<()>,
}

/// A file while it is written. Dropped before it got its own name, it is
/// deleted.
struct Unfinished<'a> {
    list: &'a UnfinishedFiles,
    path: PathBuf,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        let gone = match fs::remove_file(&self.path) {
            Ok(()) => true,
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if gone {
            self.list.remove(&self.path);
        }
    }
}

impl Copier<'_> {
    /// Copies the files one after another. One that fails does not stop the
    /// others.
    fn run<S: Source>(&self, items: &[Item], goal: &Goal, source: impl Fn(&Item) -> S) -> Outcome {
        let mut outcome = Outcome::default();
        for (i, item) in items.iter().enumerate() {
            let progress = Progress {
                name: item.name.clone(),
                number: i + 1,
                of: items.len(),
                ..Progress::default()
            };
            (self.show)(&progress);
            let copied = match (item.refused, goal) {
                (Some(refused), _) => Err(why(refused)),
                (None, Goal::Folder(folder)) => {
                    self.copy(&mut source(item), item, folder, false, progress)
                }
                (None, Goal::Open(data)) => {
                    self.copy_to_open(&mut source(item), item, data, progress)
                }
            };
            match copied {
                Ok(file) if matches!(goal, Goal::Open(_)) => outcome.open = Some(file),
                Ok(_) => {}
                Err(Failed::Cancelled) => break,
                Err(Failed::Why(text)) => outcome.failed.push((item.name.clone(), text)),
            }
        }
        outcome
    }

    /// Copies the file into a folder made for it.
    fn copy_to_open(
        &self,
        source: &mut dyn Source,
        item: &Item,
        data: &Path,
        progress: Progress,
    ) -> Result<PathBuf, Failed> {
        if names::is_program(&item.name) {
            return Err(why(PROGRAM));
        }
        let opened = data.join(OPENED_FOLDER);
        let folder = opened.join(format!("{:016x}", random()));
        fs::create_dir_all(&folder).map_err(|e| not_written(&opened, &e))?;
        let copied = self.copy(source, item, &folder, true, progress);
        if copied.is_err() {
            // Empty again: the unfinished file is gone.
            let _ = fs::remove_dir(&folder);
        }
        copied
    }

    fn copy(
        &self,
        source: &mut dyn Source,
        item: &Item,
        folder: &Path,
        to_open: bool,
        mut progress: Progress,
    ) -> Result<PathBuf, Failed> {
        let path = item.path.clone();
        // It gave its rows a moment ago: not asked again and again.
        let (size, modified) = match self.ask(source, FileAsk::Open { path }, Duration::ZERO)? {
            FileReply::Opened { size, modified } => (size, modified),
            _ => return Err(why(DAMAGED)),
        };
        // A drive that does not say is written to until it is full.
        if (self.free)(folder).is_ok_and(|free| free < size) {
            return Err(no_room(folder));
        }
        progress.size = size;
        (self.show)(&progress);

        let written = |e: &io::Error| not_written(folder, e);
        let path = folder.join(unfinished_files::name(random()));
        self.unfinished_files.add(&path).map_err(|e| {
            Failed::Why(format!(
                "The file was not copied: the list of copies in your settings folder could not \
                 be written: {e}. Check the free space on its drive, then try again."
            ))
        })?;
        let unfinished = Unfinished {
            list: &self.unfinished_files,
            path,
        };
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&unfinished.path)
            .map_err(|e| written(&e))?;
        // For a window that starts meanwhile and deletes what was left
        // behind. Some network drives have no locks.
        let _ = file.try_lock();

        let announced = self.take(source, &mut file, folder, &mut progress)?;
        file.sync_all().map_err(|e| written(&e))?;
        self.check(&mut file, folder, size, &announced, to_open)?;
        if let Some(modified) = time(modified.0) {
            let _ = file.set_modified(modified);
        }
        drop(file);

        let name = names::safe_name(&item.name);
        let copied = give_name(&unfinished.path, folder, &name).map_err(|e| written(&e))?;
        if to_open {
            // Changes to it would be lost.
            let _ = fs::metadata(&copied).and_then(|meta| {
                let mut rights = meta.permissions();
                rights.set_readonly(true);
                fs::set_permissions(&copied, rights)
            });
        }
        Ok(copied)
    }

    /// Writes the pieces to `file`; the sum the other computer gave.
    fn take(
        &self,
        source: &mut dyn Source,
        file: &mut File,
        folder: &Path,
        progress: &mut Progress,
    ) -> Result<[u8; 32], Failed> {
        loop {
            let offset = progress.done;
            let piece = self.ask(source, FileAsk::Piece { offset }, self.patience)?;
            let FileReply::Piece { bytes, end } = piece else {
                return Err(why(DAMAGED));
            };
            let left = progress.size - offset;
            // No more than was announced, and the sum with the last of it
            // only.
            let last = bytes.len() as u64 == left;
            if bytes.len() as u64 > left || last != end.is_some() || (bytes.is_empty() && !last) {
                return Err(why(DAMAGED));
            }
            (self.write)(file, &bytes).map_err(|e| not_written(folder, &e))?;
            progress.done += bytes.len() as u64;
            (self.show)(progress);
            if let Some(sum) = end {
                return Ok(sum);
            }
        }
    }

    /// Reads the file from the drive again: it is what the other computer
    /// sent, and no program when it is to be opened.
    fn check(
        &self,
        file: &mut File,
        folder: &Path,
        size: u64,
        announced: &[u8; 32],
        to_open: bool,
    ) -> Result<(), Failed> {
        let unread = |e: io::Error| not_written(folder, &e);
        file.seek(SeekFrom::Start(0)).map_err(unread)?;
        let mut sum = Sha256::new();
        let mut read = 0;
        let mut bytes = vec![0; MAX_FILE_PIECE];
        loop {
            self.go_on()?;
            let n = file.read(&mut bytes).map_err(unread)?;
            if n == 0 {
                break;
            }
            sum.update(&bytes[..n]);
            read += n as u64;
        }
        let sum: [u8; 32] = sum.finalize().into();
        if read != size || sum != *announced {
            return Err(why(DAMAGED));
        }
        if to_open {
            let mut start = Vec::new();
            file.seek(SeekFrom::Start(0)).map_err(unread)?;
            file.take(4).read_to_end(&mut start).map_err(unread)?;
            if names::starts_as_program(&start) {
                return Err(why(PROGRAM));
            }
        }
        Ok(())
    }

    fn go_on(&self) -> Result<(), Failed> {
        if self.cancel.load(Ordering::SeqCst) {
            Err(Failed::Cancelled)
        } else {
            Ok(())
        }
    }

    /// The other computer's answer; one that does not answer is asked again
    /// for as long as `patience`.
    fn ask(
        &self,
        source: &mut dyn Source,
        ask: FileAsk,
        patience: Duration,
    ) -> Result<FileReply, Failed> {
        let start = Instant::now();
        loop {
            self.go_on()?;
            let reply = source.ask(ask.clone());
            self.go_on()?;
            match reply {
                FileReply::Refused(text) => return Err(Failed::Why(text)),
                FileReply::NoAnswer(text) if start.elapsed() >= patience => {
                    return Err(Failed::Why(text));
                }
                FileReply::NoAnswer(_) => thread::sleep(self.pause),
                reply => return Ok(reply),
            }
        }
    }
}

/// Seconds since 1970 as the system's time; `None` for one it does not have.
fn time(seconds: i64) -> Option<std::time::SystemTime> {
    let by = Duration::from_secs(seconds.unsigned_abs());
    if seconds < 0 {
        UNIX_EPOCH.checked_sub(by)
    } else {
        UNIX_EPOCH.checked_add(by)
    }
}

fn no_room(folder: &Path) -> Failed {
    Failed::Why(format!(
        "There is not enough free space for this file in {}. Free some space, then copy it again.",
        folder.display()
    ))
}

/// Why nothing could be written to the folder.
fn not_written(folder: &Path, e: &io::Error) -> Failed {
    let folder_name = folder.display();
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => no_room(folder),
        io::ErrorKind::NotFound => Failed::Why(format!(
            "The folder {folder_name} is no longer there. Choose another folder."
        )),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Failed::Why(
            format!("Your account may not write to {folder_name}. Choose another folder."),
        ),
        io::ErrorKind::FileTooLarge => Failed::Why(format!(
            "The drive of {folder_name} does not take files this large. Choose a folder on \
             another drive."
        )),
        _ => Failed::Why(format!(
            "The file could not be written to {folder_name}: {e}. Check the drive, then copy it \
             again."
        )),
    }
}

/// Gives the whole file its name, or the next one that is free: a file that
/// is there is never replaced.
fn give_name(from: &Path, folder: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 1.. {
        let to = folder.join(names::numbered(name, n));
        // The name is taken by an empty file first, which fails when there
        // is one, and only that one is replaced.
        match File::options().write(true).create_new(true).open(&to) {
            Ok(taken) => drop(taken),
            Err(_) if fs::symlink_metadata(&to).is_ok() => continue,
            Err(e) => return Err(e),
        }
        return match rename(from, &to) {
            Ok(()) => Ok(to),
            Err(e) => {
                let _ = fs::remove_file(&to);
                Err(e)
            }
        };
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// A virus scanner may hold a new file for a moment.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let give_up = Instant::now() + Duration::from_secs(5);
    loop {
        match fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && e.kind() == io::ErrorKind::PermissionDenied
                    && Instant::now() < give_up =>
            {
                thread::sleep(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests;

//! Copies files of paired computers here. The service passes on what the
//! other computer sends; this program writes the files, with the user's own
//! rights. A copy gets its name once every check has passed.

mod free;
pub mod names;
pub mod reading;
pub mod unfinished_files;

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use channel::Framed;
use core_protocol::message::{
    FileAsk, FileEntry, FileRefusal, FileReply, MAX_FILE_PIECE, MAX_PATH, OPENED_FOLDER, ResultRow,
    RowOpen, ServiceReply, Timestamp, TrayRequest,
};
use sha2::{Digest, Sha256};

use crate::{format, link, model, unfinished};
use unfinished_files::UnfinishedFiles;

/// Why a file is not copied or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    NotAllowed,
    Program,
    NotAvailable,
    OnlineOnly,
    Locked,
    Interrupted,
    NoSpace,
    CannotSave,
    /// Linux without it cannot show files that are elsewhere.
    NoFuse,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Self::NotAllowed => "Not allowed",
            Self::Program => "Programs can only be copied",
            Self::NotAvailable => "Not available",
            Self::OnlineOnly => "Stored only in the cloud",
            Self::Locked => "Locked by a program",
            Self::Interrupted => "Interrupted",
            Self::NoSpace => "Not enough space",
            Self::CannotSave => "Can't save in this folder",
            Self::NoFuse => "Needs the package fuse3",
        }
    }
}

impl From<FileRefusal> for Why {
    fn from(refusal: FileRefusal) -> Self {
        match refusal {
            FileRefusal::NotAllowed => Self::NotAllowed,
            FileRefusal::NotAvailable => Self::NotAvailable,
            FileRefusal::OnlineOnly => Self::OnlineOnly,
            FileRefusal::Locked => Self::Locked,
            FileRefusal::Interrupted => Self::Interrupted,
        }
    }
}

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

/// A file or folder to copy.
#[derive(Debug, Clone)]
pub struct Item {
    pub machine: String,
    pub path: String,
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: Timestamp,
    /// That computer told the size and the date just now; else they are
    /// those of its index.
    pub exact: bool,
    /// Why it cannot be copied, known before that computer is asked.
    pub refused: Option<Why>,
}

impl Item {
    pub fn of(machine: &str, row: &ResultRow) -> Self {
        Self {
            machine: machine.to_owned(),
            path: model::full_path(row),
            name: row.name.clone(),
            folder: row.is_dir,
            size: row.size,
            modified: row.modified,
            exact: false,
            refused: not_copied(row),
        }
    }

    /// What is in this folder under the name of `entry`.
    pub fn child(&self, entry: &FileEntry) -> Self {
        // The other computer's separator, not this one's.
        let separator = if self.path.starts_with('/') {
            '/'
        } else {
            '\\'
        };
        let folder = self.path.trim_end_matches(separator);
        let path = format!("{folder}{separator}{}", entry.name);
        Self {
            machine: self.machine.clone(),
            refused: (path.len() > MAX_PATH).then_some(Why::NotAvailable),
            path,
            name: entry.name.clone(),
            folder: entry.folder,
            size: entry.size,
            modified: entry.modified,
            exact: true,
        }
    }
}

/// Why the file or folder of a row cannot be copied; `None` when it can.
pub fn not_copied(row: &ResultRow) -> Option<Why> {
    if row.open != RowOpen::Copy && !row.cut {
        Some(Why::NotAllowed)
    } else if row.cut {
        // Its whole path is not known here.
        Some(Why::NotAvailable)
    } else {
        None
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
    /// Which file it is, from 1, and of how many known by now.
    pub number: usize,
    pub of: usize,
    pub done: u64,
    pub size: u64,
}

/// What the copying tells.
#[derive(Debug, PartialEq, Eq)]
pub enum News {
    /// This file or folder was not copied.
    Failed(String, Why),
    /// This file is there to be opened.
    Open(PathBuf),
    /// Nothing is left to copy.
    Over,
}

/// What waits to be copied.
#[derive(Default)]
struct Queue(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    items: VecDeque<(Item, Goal)>,
    /// Files in all, copied ones too.
    total: usize,
    /// Nothing more is taken.
    over: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, items: Vec<Item>, goal: &Goal) -> Result<(), Vec<Item>> {
        let mut waiting = self.lock();
        if waiting.over {
            return Err(items);
        }
        waiting.total += items.len();
        let items = items.into_iter().map(|item| (item, goal.clone()));
        waiting.items.extend(items);
        Ok(())
    }

    /// The next one; with `None` the queue is over.
    fn next(&self) -> Option<(Item, Goal)> {
        let mut waiting = self.lock();
        let next = waiting.items.pop_front();
        waiting.over = next.is_none();
        next
    }

    fn end(&self) {
        let mut waiting = self.lock();
        waiting.items.clear();
        waiting.over = true;
    }
}

/// Copying in the background, one file after another.
pub struct Copying {
    queue: Arc<Queue>,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    news: Receiver<News>,
}

impl Copying {
    /// `wake` is called when there is something new to show.
    pub fn start(
        items: Vec<Item>,
        goal: &Goal,
        unfinished_files: UnfinishedFiles,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let queue = Arc::new(Queue::default());
        let _ = queue.add(items, goal);
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, news) = mpsc::channel();
        let copying = Self {
            queue: queue.clone(),
            progress: progress.clone(),
            cancel: cancel.clone(),
            news,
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
                let tell = |news| {
                    let _ = send.send(news);
                    wake();
                };
                let copier = Copier {
                    queue: &queue,
                    begun: Cell::new(0),
                    unfinished_files,
                    cancel: &cancel,
                    show: &show,
                    tell: &tell,
                    patience: PATIENCE,
                    pause: PAUSE,
                    free: free::bytes,
                    write: |file, bytes| file.write_all(bytes),
                };
                copier.run(|item: &Item| Service::new(&item.machine, cancel.clone()));
            })?;
        Ok(copying)
    }

    /// Copies these too, after the others; gives them back when it is over.
    pub fn add(&self, items: Vec<Item>, goal: &Goal) -> Result<(), Vec<Item>> {
        self.queue.add(items, goal)
    }

    pub fn progress(&self) -> Progress {
        self.progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops it, and what waits is not copied.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        // What is added from now on needs another one.
        self.queue.end();
    }

    /// The next thing it tells, if there is one.
    pub fn news(&self) -> Option<News> {
        match self.news.try_recv() {
            Ok(news) => Some(news),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(News::Over),
        }
    }
}

/// The line about the copying: "Copying 2 of 3: plan.pdf, 223 MB of 2.1 GB".
pub fn line(p: &Progress, opens: bool) -> String {
    let mut line = if opens {
        format!("Opening {}", p.name)
    } else {
        let count = |n: usize| format::count(n as u64);
        format!("Copying {} of {}: {}", count(p.number), count(p.of), p.name)
    };
    if p.size > 0 {
        line += &format!(", {} of {}", format::size(p.done), format::size(p.size));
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

    /// The answer; `None` when the service is not there or gave none.
    fn answer(&mut self, ask: FileAsk) -> Option<FileReply> {
        let mut link = match self.link.take() {
            Some(link) => link,
            None => link::connect(&link::service_name()).ok()?,
        };
        self.last_id += 1;
        let request = TrayRequest::File {
            id: self.last_id,
            machine: self.machine.clone(),
            copy: self.copy,
            ask,
        };
        link.send(&request).ok()?;
        let start = Instant::now();
        while !self.cancel.load(Ordering::SeqCst) && start.elapsed() < ANSWER {
            match link.poll().ok()? {
                Some(ServiceReply::File { id, reply }) if id == self.last_id => {
                    self.link = Some(link);
                    return Some(reply);
                }
                Some(_) => {}
                None if link.is_closed() => break,
                None => thread::sleep(Duration::from_millis(1)),
            }
        }
        None
    }
}

impl Source for Service {
    fn ask(&mut self, ask: FileAsk) -> FileReply {
        self.answer(ask).unwrap_or(FileReply::NoAnswer)
    }
}

/// How a copy failed.
#[derive(Debug, PartialEq, Eq)]
enum Failed {
    Cancelled,
    Why(Why),
    /// The other computer answers no more: what is left of its folder is
    /// not asked for either.
    Gone(Why),
}

struct Copier<'a> {
    queue: &'a Queue,
    /// How many files were begun.
    begun: Cell<usize>,
    unfinished_files: UnfinishedFiles,
    cancel: &'a AtomicBool,
    show: &'a dyn Fn(&Progress),
    tell: &'a dyn Fn(News),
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
    /// Copies what is in the queue, one after another. One that fails does
    /// not stop the others.
    fn run<S: Source>(&self, source: impl Fn(&Item) -> S) {
        // What was given to a folder: asked once, as that computer gave its
        // rows a moment ago.
        let at_once = Duration::ZERO;
        while let Some((item, goal)) = self.queue.next() {
            let copied = match (item.refused, &goal) {
                (Some(refused), _) => {
                    self.begin(&item);
                    Err(Failed::Why(refused))
                }
                (None, Goal::Open(_)) if item.folder => {
                    self.begin(&item);
                    Err(Failed::Why(Why::NotAvailable))
                }
                (None, Goal::Folder(to)) if item.folder => self.copy_folder(&source, &item, to),
                (None, Goal::Folder(to)) => self
                    .copy(&mut source(&item), &item, to, false, at_once)
                    .map(drop),
                (None, Goal::Open(data)) => self
                    .copy_to_open(&mut source(&item), &item, data)
                    .map(|file| (self.tell)(News::Open(file))),
            };
            match copied {
                Ok(()) => {}
                Err(Failed::Cancelled) => self.queue.end(),
                Err(Failed::Why(why) | Failed::Gone(why)) => self.failed(&item, why),
            }
        }
        (self.tell)(News::Over);
    }

    fn failed(&self, item: &Item, why: Why) {
        (self.tell)(News::Failed(item.name.clone(), why));
    }

    /// The next file is this one.
    fn begin(&self, item: &Item) -> Progress {
        self.begun.set(self.begun.get() + 1);
        let progress = Progress {
            name: item.name.clone(),
            number: self.begun.get(),
            ..Progress::default()
        };
        self.shown(progress)
    }

    fn shown(&self, mut progress: Progress) -> Progress {
        progress.of = self.queue.lock().total;
        (self.show)(&progress);
        progress
    }

    /// Copies a folder with everything in it. What fails is told, and the
    /// rest goes on.
    fn copy_folder<S: Source>(
        &self,
        source: &impl Fn(&Item) -> S,
        item: &Item,
        to: &Path,
    ) -> Result<(), Failed> {
        self.begin(item);
        // Not one inside the other: how deep they go is up to that computer.
        let mut folders = vec![(item.clone(), to.to_owned())];
        let mut first = true;
        while let Some((folder, to)) = folders.pop() {
            match self.copy_files(source, &folder, &to, first, &mut folders) {
                Err(Failed::Why(why)) if !first => self.failed(&folder, why),
                copied => copied?,
            }
            first = false;
        }
        Ok(())
    }

    /// Makes the folder in `to` and copies its files into it; its folders
    /// are added to `folders`. `first`: the folder the user copies.
    fn copy_files<S: Source>(
        &self,
        source: &impl Fn(&Item) -> S,
        folder: &Item,
        to: &Path,
        first: bool,
        folders: &mut Vec<(Item, PathBuf)>,
    ) -> Result<(), Failed> {
        let mut made = None;
        let mut after = String::new();
        loop {
            let patience = if first && made.is_none() {
                Duration::ZERO
            } else {
                self.patience
            };
            let (entries, more) = match self.list(&mut source(folder), folder, after, patience) {
                // The folders named by now are copied all the same.
                Err(Failed::Why(why)) if made.is_some() => {
                    self.failed(folder, why);
                    return Ok(());
                }
                listed => listed?,
            };
            let to = match &made {
                Some(made) => made,
                None => {
                    if first {
                        // It is no file itself.
                        self.begun.set(self.begun.get() - 1);
                        self.queue.lock().total -= 1;
                    }
                    let name = names::safe_name(&folder.name);
                    made.insert(make_folder(to, &name).map_err(|e| not_written(&e))?)
                }
            };
            let files = entries.iter().filter(|e| !e.folder).count();
            self.queue.lock().total += files;
            for entry in &entries {
                self.go_on()?;
                let child = folder.child(entry);
                if let Some(why) = child.refused {
                    if !child.folder {
                        self.begin(&child);
                    }
                    self.failed(&child, why);
                } else if child.folder {
                    folders.push((child, to.clone()));
                } else {
                    match self.copy(&mut source(&child), &child, to, false, self.patience) {
                        Err(Failed::Why(why)) => self.failed(&child, why),
                        copied => drop(copied?),
                    }
                }
            }
            match entries.into_iter().next_back() {
                Some(last) if more => after = last.name,
                _ => return Ok(()),
            }
        }
    }

    /// A part of what is in the folder, and whether there is more.
    fn list(
        &self,
        source: &mut dyn Source,
        folder: &Item,
        after: String,
        patience: Duration,
    ) -> Result<(Vec<FileEntry>, bool), Failed> {
        self.asker(patience).list(source, folder, after)
    }

    fn asker(&self, patience: Duration) -> Asker<'_> {
        Asker {
            cancel: self.cancel,
            patience,
            pause: self.pause,
        }
    }

    /// Copies the file into a folder made for it.
    fn copy_to_open(
        &self,
        source: &mut dyn Source,
        item: &Item,
        data: &Path,
    ) -> Result<PathBuf, Failed> {
        if names::is_program(&item.name) {
            self.begin(item);
            return Err(Failed::Why(Why::Program));
        }
        let folder = data.join(OPENED_FOLDER).join(format!("{:016x}", random()));
        fs::create_dir_all(&folder).map_err(|e| not_written(&e))?;
        let copied = self.copy(source, item, &folder, true, Duration::ZERO);
        if copied.is_err() {
            // Empty again: the unfinished file is gone.
            let _ = fs::remove_dir(&folder);
        }
        copied
    }

    /// `patience`: how long that computer is asked for the file when it
    /// does not answer.
    fn copy(
        &self,
        source: &mut dyn Source,
        item: &Item,
        folder: &Path,
        to_open: bool,
        patience: Duration,
    ) -> Result<PathBuf, Failed> {
        let mut progress = self.begin(item);
        let (size, modified) = self.asker(patience).open(source, item)?;
        // A drive that does not say is written to until it is full.
        if (self.free)(folder).is_ok_and(|free| free < size) {
            return Err(Failed::Why(Why::NoSpace));
        }
        progress.size = size;
        progress = self.shown(progress);

        let written = |e: &io::Error| not_written(e);
        let path = folder.join(unfinished_files::name(random()));
        self.unfinished_files.add(&path).map_err(|e| written(&e))?;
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

        let announced = self.take(source, &mut file, progress)?;
        file.sync_all().map_err(|e| written(&e))?;
        self.check(&mut file, size, &announced, to_open)?;
        #[cfg(windows)]
        mark_as_foreign(&unfinished.path);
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
        mut progress: Progress,
    ) -> Result<[u8; 32], Failed> {
        loop {
            let asker = self.asker(self.patience);
            let (bytes, end) = asker.piece(source, progress.done, progress.size)?;
            (self.write)(file, &bytes).map_err(|e| not_written(&e))?;
            progress.done += bytes.len() as u64;
            progress = self.shown(progress);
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
        size: u64,
        announced: &[u8; 32],
        to_open: bool,
    ) -> Result<(), Failed> {
        let unread = |e: io::Error| not_written(&e);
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
            return Err(Failed::Why(Why::Interrupted));
        }
        if to_open {
            let mut start = Vec::new();
            file.seek(SeekFrom::Start(0)).map_err(unread)?;
            file.take(4).read_to_end(&mut start).map_err(unread)?;
            if names::starts_as_program(&start) {
                return Err(Failed::Why(Why::Program));
            }
        }
        Ok(())
    }

    fn go_on(&self) -> Result<(), Failed> {
        self.asker(Duration::ZERO).go_on()
    }
}

/// Asks the other computer until it answers.
struct Asker<'a> {
    cancel: &'a AtomicBool,
    /// How long one that does not answer is asked again.
    patience: Duration,
    /// Between two of those questions.
    pause: Duration,
}

impl Asker<'_> {
    fn go_on(&self) -> Result<(), Failed> {
        if self.cancel.load(Ordering::SeqCst) {
            Err(Failed::Cancelled)
        } else {
            Ok(())
        }
    }

    /// The size and the date of the file whose pieces come next.
    fn open(&self, source: &mut dyn Source, file: &Item) -> Result<(u64, Timestamp), Failed> {
        let path = file.path.clone();
        match self.ask(source, FileAsk::Open { path }, Why::NotAvailable)? {
            FileReply::Opened { size, modified } => Ok((size, modified)),
            _ => Err(Failed::Why(Why::Interrupted)),
        }
    }

    /// The bytes from `offset` on of a file of `size`; with the last ones
    /// its sum.
    fn piece(
        &self,
        source: &mut dyn Source,
        offset: u64,
        size: u64,
    ) -> Result<(Vec<u8>, Option<[u8; 32]>), Failed> {
        let piece = self.ask(source, FileAsk::Piece { offset }, Why::Interrupted)?;
        if let FileReply::Piece { bytes, end } = piece {
            let (left, count) = (size - offset, bytes.len() as u64);
            // No more than was announced, and the sum with the last of it
            // only.
            let last = count == left;
            if count <= left && last == end.is_some() && (count > 0 || last) {
                return Ok((bytes, end));
            }
        }
        Err(Failed::Why(Why::Interrupted))
    }

    /// A part of what is in the folder, and whether there is more.
    fn list(
        &self,
        source: &mut dyn Source,
        folder: &Item,
        after: String,
    ) -> Result<(Vec<FileEntry>, bool), Failed> {
        let ask = FileAsk::List {
            path: folder.path.clone(),
            after: after.clone(),
        };
        match self.ask(source, ask, Why::NotAvailable)? {
            // Each part goes on behind the last: more without a step on
            // would never end.
            FileReply::Listed { entries, more }
                if entries.is_sorted_by(|a, b| a.name <= b.name)
                    && entries.first().map_or(!more, |first| first.name > after) =>
            {
                Ok((entries, more))
            }
            _ => Err(Failed::Why(Why::Interrupted)),
        }
    }

    /// The other computer's answer; one that does not answer for as long as
    /// `patience` is `gone`. While it lets the file wait for its turn, it is
    /// asked without end.
    fn ask(&self, source: &mut dyn Source, ask: FileAsk, gone: Why) -> Result<FileReply, Failed> {
        let (mut answered, mut patience) = (Instant::now(), self.patience);
        loop {
            self.go_on()?;
            let reply = source.ask(ask.clone());
            self.go_on()?;
            match reply {
                FileReply::Refused(refusal) => return Err(Failed::Why(refusal.into())),
                FileReply::NoAnswer if answered.elapsed() >= patience => {
                    return Err(Failed::Gone(gone));
                }
                FileReply::NoAnswer => {}
                // It is there: worth waiting for from now on.
                FileReply::Wait => (answered, patience) = (Instant::now(), PATIENCE),
                reply => return Ok(reply),
            }
            thread::sleep(self.pause);
        }
    }
}

/// Windows warns before it runs a file of another computer, and Office
/// opens it protected. A drive that keeps no such marks has none.
#[cfg(windows)]
fn mark_as_foreign(file: &Path) {
    let mut mark = file.as_os_str().to_owned();
    mark.push(":Zone.Identifier");
    let _ = fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

/// Makes the folder under its name, or the next one that is free.
fn make_folder(parent: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 1.. {
        let folder = parent.join(names::numbered(name, n));
        match fs::create_dir(&folder) {
            Err(_) if fs::symlink_metadata(&folder).is_ok() => {}
            made => return made.map(|()| folder),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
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

/// Why nothing could be written.
fn not_written(e: &io::Error) -> Failed {
    Failed::Why(match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Why::NoSpace,
        _ => Why::CannotSave,
    })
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

//! The file, its tables and its key: open, the format number, locked and
//! unlocked.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use redb::{
    Database, DatabaseError, Durability, ReadTransaction, ReadableTable, ReadableTableMetadata,
    StorageError, TableDefinition, TableHandle as _, WriteTransaction,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use core_protocol::message::MAX_WORK_TEXT;

use crate::blocks::{self, At, Blocks};
use crate::change::Write;
use crate::convert;
use crate::crypt::{self, Cost, Head, Key, Keys, Kind, Secret};
use crate::ids::Ids;
use crate::records::{FileRecord, Task, WorkState};
use crate::words;
use crate::work::anew;
use crate::{Error, Result};

pub const FILE: &str = "media.redb";
pub const BAD: &str = "media.redb.bad";
/// The format of the file. A file with a higher number is refused.
pub const FORMAT: u32 = 6;
/// As format 5, without the words of the texts.
const WITHOUT_WORDS: u32 = 3;
/// As format 5, with words that still have some accents.
const WITH_ACCENTS: u32 = 4;
/// As the present format, with every file that could not be opened as
/// failed, and PDFs read only up to a time limit.
const UNSORTED: u32 = 5;
/// The reason such a file has there.
const NOT_OPENED: &str = "cannot be opened";
/// A text cut at the limit may be shorter than it by less than this.
const NEAR_LIMIT: usize = 1024;

/// What is made anew from the texts.
const WORD_TABLES: [Def; 4] = [
    words::WORDS.def,
    words::FOUND.def,
    words::PARTS.def,
    words::LIVE.def,
];

pub(crate) type Def = TableDefinition<'static, &'static [u8], &'static [u8]>;

/// A table of sealed records; its number is bound into every seal.
pub(crate) struct Tab {
    pub def: Def,
    pub n: u8,
}

pub(crate) const fn tab(name: &'static str, n: u8) -> Tab {
    Tab {
        def: TableDefinition::new(name),
        n,
    }
}

/// The format number, the wrapped key, the next image number.
pub(crate) const META: Def = TableDefinition::new("meta");
/// Hash of a path -> the file's number.
pub(crate) const PATHS: Def = TableDefinition::new("paths");
/// Blocks (`crate::blocks`): path, size, time and work of files.
pub(crate) const FILES: Tab = tab("files", 8);
/// Blocks: what is kept of the texts beside their folded copies.
pub(crate) const TEXT: Tab = tab("texts", 9);
/// Blocks: the folded copies of the texts, which are searched.
pub(crate) const SEARCH: Tab = tab("copies", 10);
pub(crate) const TAGS: Tab = tab("tags", 4);
/// Hash of a category name, then the image number -> the score.
pub(crate) const CATS: Tab = tab("categories", 5);
/// Image number and a count -> a vector.
pub(crate) const VECTORS: Tab = tab("vectors", 6);
/// Image number -> the folded copy of its description.
pub(crate) const DESCRIBED: Tab = tab("descriptions", 11);

const RECORDS: [Def; 13] = [
    PATHS,
    FILES.def,
    TEXT.def,
    SEARCH.def,
    TAGS.def,
    CATS.def,
    VECTORS.def,
    DESCRIBED.def,
    words::WORDS.def,
    words::FOUND.def,
    words::PARTS.def,
    words::LIVE.def,
    words::WAITS,
];

const FORMAT_KEY: &[u8] = b"format";
pub(crate) const HEAD_KEY: &[u8] = b"head";
pub(crate) const NEXT_KEY: &[u8] = b"next";
/// How large the file was after it was last cleaned up, and how many
/// files it held.
const SIZE_KEY: &[u8] = b"size";
/// When it was last cleaned up, or begun.
pub(crate) const CLEANED_KEY: &[u8] = b"cleaned";
/// There once an earlier wrapped key or all records are to leave the file.
pub(crate) const CLEAN_NOW_KEY: &[u8] = b"clean now";
/// There once files were deleted, whose records are to leave the file.
pub(crate) const DELETED_KEY: &[u8] = b"deleted";

pub(crate) fn other<E: std::error::Error + Send + Sync + 'static>(e: E) -> io::Error {
    io::Error::other(e)
}

/// Reading a table in either kind of transaction.
pub(crate) trait Reads {
    fn get(&self, def: Def, key: &[u8]) -> io::Result<Option<Vec<u8>>>;
    /// Every row from `from` up to and with `to`.
    fn range(&self, def: Def, from: &[u8], to: &[u8]) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>>;
    /// Every key of the table.
    fn keys(&self, def: Def) -> io::Result<Vec<Vec<u8>>>;
}

impl<R: Reads> Reads for &R {
    fn get(&self, def: Def, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        (**self).get(def, key)
    }

    fn range(&self, def: Def, from: &[u8], to: &[u8]) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        (**self).range(def, from, to)
    }

    fn keys(&self, def: Def) -> io::Result<Vec<Vec<u8>>> {
        (**self).keys(def)
    }
}

macro_rules! reads {
    ($transaction:ty) => {
        impl Reads for $transaction {
            fn get(&self, def: Def, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
                let table = self.open_table(def).map_err(other)?;
                let value = table.get(key).map_err(other)?;
                Ok(value.map(|v| v.value().to_vec()))
            }

            fn range(
                &self,
                def: Def,
                from: &[u8],
                to: &[u8],
            ) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
                let table = self.open_table(def).map_err(other)?;
                let mut out = Vec::new();
                for row in table.range::<&[u8]>(from..=to).map_err(other)? {
                    let (key, value) = row.map_err(other)?;
                    out.push((key.value().to_vec(), value.value().to_vec()));
                }
                Ok(out)
            }

            fn keys(&self, def: Def) -> io::Result<Vec<Vec<u8>>> {
                let table = self.open_table(def).map_err(other)?;
                let mut out = Vec::new();
                for row in table.iter().map_err(other)? {
                    out.push(row.map_err(other)?.0.value().to_vec());
                }
                Ok(out)
            }
        }
    };
}

reads!(ReadTransaction);
reads!(WriteTransaction);

/// Reads the file as it was at one moment. The file is not replaced while
/// there is one.
pub(crate) struct Reader {
    // Ends before it is no longer counted.
    tx: ReadTransaction,
    _counted: Arc<()>,
}

impl std::ops::Deref for Reader {
    type Target = ReadTransaction;

    fn deref(&self) -> &ReadTransaction {
        &self.tx
    }
}

impl Reads for Reader {
    fn get(&self, def: Def, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        self.tx.get(def, key)
    }

    fn range(&self, def: Def, from: &[u8], to: &[u8]) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.tx.range(def, from, to)
    }

    fn keys(&self, def: Def) -> io::Result<Vec<Vec<u8>>> {
        self.tx.keys(def)
    }
}

pub(crate) fn put(tx: &WriteTransaction, def: Def, key: &[u8], value: &[u8]) -> io::Result<()> {
    let mut table = tx.open_table(def).map_err(other)?;
    table.insert(key, value).map_err(other)?;
    Ok(())
}

pub(crate) fn del(tx: &WriteTransaction, def: Def, key: &[u8]) -> io::Result<()> {
    let mut table = tx.open_table(def).map_err(other)?;
    table.remove(key).map_err(other)?;
    Ok(())
}

/// What a sealed record read as.
pub(crate) enum Got<T> {
    None,
    /// It was changed, moved or cut: it is refused.
    Bad,
    Some(T),
}

pub(crate) fn read<T: DeserializeOwned>(
    from: &impl Reads,
    keys: &Keys,
    tab: &Tab,
    key: &[u8],
) -> io::Result<Got<T>> {
    let Some(sealed) = from.get(tab.def, key)? else {
        return Ok(Got::None);
    };
    let Some(plain) = keys.open(tab.n, key, &sealed) else {
        return Ok(Got::Bad);
    };
    Ok(match postcard::from_bytes(&plain) {
        Ok(value) => Got::Some(value),
        Err(_) => Got::Bad,
    })
}

pub(crate) fn write<T: Serialize>(
    tx: &WriteTransaction,
    keys: &Keys,
    tab: &Tab,
    key: &[u8],
    value: &T,
) -> io::Result<()> {
    let plain = Zeroizing::new(postcard::to_stdvec(value).map_err(other)?);
    put(tx, tab.def, key, &keys.seal(tab.n, key, &plain)?)
}

/// What is held while unlocked.
pub(crate) struct Unlocked {
    pub keys: Arc<Keys>,
    /// Kind of work, where it stands, image number: the waiting list and
    /// the counts. It is made from the files' records at every unlock.
    pub queue: BTreeSet<(u8, u8, u64)>,
    /// Files whose text is stored in part, with the kind of work that
    /// reads them.
    pub cut: HashMap<u64, u8>,
    /// Files whose text was read as a document's.
    pub read_as_documents: Ids,
    /// They and every PDF.
    pub documents: Ids,
    pub words: words::Index,
}

/// How the file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    New,
    Existing,
    /// It was in an older format: a new one is in its place.
    Older,
    /// It could not be read: it is now `media.redb.bad` and a new one is
    /// in its place.
    SetAside,
}

pub struct MediaDb {
    pub(crate) file: RwLock<Database>,
    /// Where the file is; none for a store in memory.
    pub(crate) path: Option<PathBuf>,
    /// The file is of format 2 and waits for its conversion.
    pub(crate) old: AtomicBool,
    /// The key of such a file, once it was unlocked.
    pub(crate) waits: Mutex<Option<Arc<Keys>>>,
    state: Mutex<Option<Unlocked>>,
    /// Held by whoever changes records; it holds when changes were last
    /// forced to the disk. Taken before `state`.
    pub(crate) writing: Mutex<Instant>,
    /// Changes made since they were last forced to the disk.
    unforced: AtomicU32,
    /// Changes begun, and requests that a copy being made ends: it holds
    /// only what was there when it was begun.
    begun: AtomicU64,
    /// Held by every [`Reader`].
    readers: Arc<()>,
}

/// A change begun this long after changes were last forced to the disk
/// first forces those before it.
const FORCE_AFTER: Duration = Duration::from_secs(5);
/// So does a change begun after this many others. The file reuses the room
/// of replaced records only once they are forced to the disk: without
/// this it grows by a multiple of what it holds.
const FORCE_EVERY: u32 = 128;
/// A file is cleaned up when it has grown by half and by this much.
const GROWN: u64 = 1024 * 1024;
/// Records of deleted files leave the file at most this often, in seconds.
const CLEAN_EVERY: u64 = 7 * 24 * 60 * 60;
/// Bytes copied in one change, and the memory it may take.
const COPIED: usize = 16 * 1024 * 1024;
const COPY_MEMORY: usize = 64 * 1024 * 1024;

/// What a change of records holds while it is made.
pub(crate) type Writer<'a> = (MutexGuard<'a, Instant>, MutexGuard<'a, Option<Unlocked>>);

impl Drop for MediaDb {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// Tries again for two seconds.
fn patiently<T, E>(
    mut step: impl FnMut() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    for _ in 0..20 {
        if let Ok(done) = step() {
            return Ok(done);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    step()
}

/// Gives the drive back what the file does not use, and writes down how
/// large it is now, how many files it holds and when that was.
fn shrink(file: &mut Database, path: &Path, files: u64, now: u64) -> Result<()> {
    while file.compact().map_err(other)? {}
    let size = fs::metadata(path)?.len();
    let tx = file.begin_write().map_err(other)?;
    put(&tx, META, SIZE_KEY, &[id_key(size), id_key(files)].concat())?;
    put(&tx, META, CLEANED_KEY, &id_key(now))?;
    tx.commit().map_err(other)?;
    Ok(())
}

/// Seconds since 1970.
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn empty() -> io::Result<Database> {
    Database::builder()
        .create_with_backend(redb::backends::InMemoryBackend::new())
        .map_err(other)
}

fn unreadable(e: &DatabaseError) -> bool {
    match e {
        DatabaseError::RepairAborted | DatabaseError::UpgradeRequired(_) => true,
        DatabaseError::Storage(StorageError::Corrupted(_)) => true,
        DatabaseError::Storage(StorageError::Io(e)) => matches!(
            e.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

fn broken<E: Into<redb::Error>>(e: E) -> Error {
    match e.into() {
        redb::Error::Corrupted(_) => Error::Unreadable,
        e => Error::Io(other(e)),
    }
}

#[derive(Debug)]
struct Filling(redb::backends::InMemoryBackend, Arc<AtomicBool>);

impl redb::StorageBackend for Filling {
    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }
    fn read(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        self.0.read(offset, len)
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
    fn sync_data(&self, eventual: bool) -> io::Result<()> {
        self.0.sync_data(eventual)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        if self.1.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.0.write(offset, data)
    }
}

pub(crate) fn id_key(id: u64) -> [u8; 8] {
    id.to_be_bytes()
}

pub(crate) fn id_of(key: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(key.get(..8)?.try_into().ok()?))
}

impl MediaDb {
    /// Opens `media.redb` in the folder, or starts it.
    pub fn open(folder: &Path) -> Result<(Self, Started)> {
        let path = folder.join(FILE);
        let existed = path.exists();
        // Left by a conversion that was cut short.
        convert::remove(&convert::new_path(&path))?;
        match Self::at(&path) {
            Ok(db) if existed => Ok((db.of_this_format()?, Started::Existing)),
            Ok(db) => Ok((db, Started::New)),
            // Its records are made again from the files.
            Err(Error::Older) if existed => {
                fs::remove_file(&path)?;
                Ok((Self::at(&path)?, Started::Older))
            }
            Err(Error::Unreadable) if existed => {
                let bad = folder.join(BAD);
                if bad.exists() {
                    fs::remove_file(&bad)?;
                }
                fs::rename(&path, &bad)?;
                Ok((Self::at(&path)?, Started::SetAside))
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn at(path: &Path) -> Result<Self> {
        match Database::create(path) {
            Ok(db) => Self::prepare(db, Some(path)),
            Err(e) if unreadable(&e) => Err(Error::Unreadable),
            Err(e) => Err(Error::Io(other(e))),
        }
    }

    /// A store in memory, for tests.
    pub fn in_memory() -> Result<Self> {
        Self::prepare(empty()?, None)
    }

    /// For tests: in memory, and on a full disk once `full` is set.
    #[doc(hidden)]
    pub fn in_memory_until(full: Arc<AtomicBool>) -> Result<Self> {
        let backend = Filling(redb::backends::InMemoryBackend::new(), full);
        let db = Database::builder()
            .create_with_backend(backend)
            .map_err(other)?;
        Self::prepare(db, None)
    }

    fn prepare(db: Database, path: Option<&Path>) -> Result<Self> {
        let tx = db.begin_write().map_err(broken)?;
        let (mut old, mut without_words) = (false, false);
        {
            let mut meta = tx.open_table(META).map_err(broken)?;
            let format = meta
                .get(FORMAT_KEY)
                .map_err(broken)?
                .map(|v| v.value().to_vec());
            match format {
                None => {
                    meta.insert(FORMAT_KEY, FORMAT.to_be_bytes().as_slice())
                        .map_err(broken)?;
                    meta.insert(CLEANED_KEY, id_key(now()).as_slice())
                        .map_err(broken)?;
                }
                Some(bytes) => {
                    let number: [u8; 4] =
                        bytes.as_slice().try_into().map_err(|_| Error::Unreadable)?;
                    let number = u32::from_be_bytes(number);
                    if number > FORMAT {
                        return Err(Error::Newer);
                    }
                    old = number == crate::old::FORMAT;
                    without_words = matches!(number, WITHOUT_WORDS | WITH_ACCENTS);
                    if number < UNSORTED && !old && !without_words {
                        return Err(Error::Older);
                    }
                }
            }
            if let Some(head) = meta.get(HEAD_KEY).map_err(broken)? {
                postcard::from_bytes::<Head>(head.value()).map_err(|_| Error::Unreadable)?;
            }
        }
        if old {
            tx.abort().map_err(broken)?;
        } else {
            if without_words {
                for def in WORD_TABLES {
                    tx.delete_table(def).map_err(broken)?;
                }
            }
            for def in RECORDS {
                tx.open_table(def).map_err(broken)?;
            }
            if without_words {
                words::all_wait(&tx)?;
                put(&tx, META, FORMAT_KEY, &UNSORTED.to_be_bytes())?;
            }
            tx.commit().map_err(broken)?;
        }
        Ok(Self {
            file: RwLock::new(db),
            path: path.map(Path::to_owned),
            old: AtomicBool::new(old),
            waits: Mutex::new(None),
            state: Mutex::new(None),
            writing: Mutex::new(Instant::now()),
            unforced: AtomicU32::new(0),
            begun: AtomicU64::new(0),
            readers: Arc::new(()),
        })
    }

    /// An old file without a key has nothing in it to convert: a new one
    /// takes its place.
    fn of_this_format(self) -> Result<Self> {
        if self.old.load(Ordering::Relaxed) && self.head()?.is_none() {
            self.start_anew(None)?;
        }
        Ok(self)
    }

    /// A new file without records takes the place of the present one.
    fn start_anew(&self, head: Option<&Head>) -> Result<()> {
        let path = self.path.as_ref().ok_or(Error::Unreadable)?;
        let new = convert::new_path(path);
        convert::remove(&new)?;
        let to = Self::at(&new)?;
        if head.is_some() {
            to.set_head(head)?;
        }
        drop(to);
        self.replace_with(&new)
    }

    /// The file at `new`, which is closed, takes the place of the present
    /// one. On an error the present one is open again.
    pub(crate) fn replace_with(&self, new: &Path) -> Result<()> {
        let mut file = self.file.write().unwrap_or_else(PoisonError::into_inner);
        self.replace(&mut file, new)
    }

    fn replace(&self, file: &mut Database, new: &Path) -> Result<()> {
        let path = self.path.as_ref().ok_or(Error::Unreadable)?;
        // Closed first: an open file cannot be replaced everywhere.
        *file = empty()?;
        // A virus scanner may hold a file for a moment.
        let renamed = patiently(|| fs::rename(new, path));
        *file = patiently(|| Database::open(path)).map_err(other)?;
        renamed?;
        #[cfg(unix)]
        if let Some(folder) = path.parent() {
            fs::File::open(folder)?.sync_all()?;
        }
        self.old.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Whether something is to leave the file at once.
    pub fn clean_now(&self) -> bool {
        self.path.is_some()
            && !self.old.load(Ordering::Relaxed)
            && self
                .reader()
                .and_then(|rx| rx.get(META, CLEAN_NOW_KEY))
                .is_ok_and(|mark| mark.is_some())
    }

    /// Puts a copy that holds only what is in use in the place of the file,
    /// when that is due: an earlier wrapped key or all records are to leave
    /// it, files were deleted and the last time is a week ago, it has grown
    /// by half, or a third of the files is gone. Gives whether it was done;
    /// not while something reads the file. No key is needed. Changes wait
    /// meanwhile; it ends once `go_on` says so.
    pub fn tidy(&self, go_on: &dyn Fn() -> bool) -> Result<bool> {
        self.tidy_at(now(), go_on)
    }

    pub(crate) fn tidy_at(&self, now: u64, go_on: &dyn Fn() -> bool) -> Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        if self.old.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let known = self
            .guard()
            .as_ref()
            .map(|un| (un.queue.len() / Task::ALL.len()) as u64);
        let (before, cleaned, deleted) = {
            let rx = self.reader()?;
            (
                rx.get(META, SIZE_KEY)?.unwrap_or_default(),
                rx.get(META, CLEANED_KEY)?.as_deref().and_then(id_of),
                rx.get(META, DELETED_KEY)?.is_some(),
            )
        };
        let number = |at: usize| before.get(at..).and_then(id_of).unwrap_or(0);
        let (size_then, files_then) = (number(0), number(8));
        let files = known.unwrap_or(files_then);
        let limit = size_then.saturating_add(size_then / 2);
        let grown = fs::metadata(path)?.len() > limit.saturating_add(GROWN);
        let emptied = files < files_then - files_then / 3;
        // One that was never cleaned up this way may hold anything.
        let deleted = cleaned.is_none_or(|at| deleted && now.abs_diff(at) >= CLEAN_EVERY);
        if !self.clean_now() && !deleted && !grown && !emptied {
            return Ok(false);
        }
        let begun = self.make_copy(&mut writing, files, now, go_on)?;
        self.take_copy(begun, &mut self.guard())
    }

    /// Copies the file as it is into a new one beside it. Gives which
    /// changes the copy has ([`Self::take_copy`]).
    fn make_copy(
        &self,
        writing: &mut Instant,
        files: u64,
        now: u64,
        go_on: &dyn Fn() -> bool,
    ) -> Result<u64> {
        let new = convert::new_path(self.path.as_ref().ok_or(Error::Unreadable)?);
        convert::remove(&new)?;
        self.force(writing)?;
        let begun = self.begun.load(Ordering::SeqCst);
        let go_on = || go_on() && self.begun.load(Ordering::SeqCst) == begun;
        let copied = self
            .copy_rows(&new, &go_on)
            .and_then(|mut to| shrink(&mut to, &new, files, now));
        if let Err(e) = copied {
            let _ = convert::remove(&new);
            return Err(e);
        }
        Ok(begun)
    }

    /// Every row in use, sealed as it is.
    fn copy_rows(&self, new: &Path, go_on: &dyn Fn() -> bool) -> Result<Database> {
        let rx = self.reader()?;
        let to = Database::builder()
            .set_cache_size(COPY_MEMORY)
            .create(new)
            .map_err(other)?;
        for def in [META].into_iter().chain(RECORDS) {
            let from = rx.open_table(def).map_err(other)?;
            let marks = def.name() == META.name();
            let mut rows = from.iter().map_err(other)?;
            let mut done = false;
            while !done {
                if !go_on() {
                    return Err(Error::Stopped);
                }
                let tx = to.begin_write().map_err(other)?;
                {
                    let mut table = tx.open_table(def).map_err(other)?;
                    let mut copied = 0;
                    while !done && copied < COPIED {
                        let Some(row) = rows.next() else {
                            done = true;
                            break;
                        };
                        let (key, value) = row.map_err(other)?;
                        let (key, value) = (key.value(), value.value());
                        if marks && [CLEAN_NOW_KEY, DELETED_KEY].contains(&key) {
                            continue;
                        }
                        table.insert(key, value).map_err(other)?;
                        copied += key.len() + value.len();
                    }
                    if done && !marks {
                        let whole = table.len().map_err(other)? == from.len().map_err(other)?;
                        if !whole {
                            return Err(Error::Unreadable);
                        }
                    }
                }
                tx.commit().map_err(other)?;
            }
        }
        Ok(to)
    }

    /// The copy takes the place of the file, once nothing reads that; the
    /// file stays when it was changed since. `un` is held: whoever changes
    /// something holds it, or `writing`.
    fn take_copy(&self, begun: u64, un: &mut Option<Unlocked>) -> Result<bool> {
        let new = convert::new_path(self.path.as_ref().ok_or(Error::Unreadable)?);
        // Nothing begins to read from here on.
        let mut file = self.file.write().unwrap_or_else(PoisonError::into_inner);
        let read = || match Arc::strong_count(&self.readers) {
            1 => Ok(()),
            _ => Err(()),
        };
        let taken = if self.begun.load(Ordering::SeqCst) != begun {
            Err(Error::Stopped)
        } else if patiently(read).is_err() {
            Ok(false)
        } else {
            self.replace(&mut file, &new)
                .and_then(|()| self.note_size(&file))
                .map(|()| true)
        };
        if !matches!(taken, Ok(true)) {
            let _ = convert::remove(&new);
            // Not even the present file could be opened again.
            let there = file
                .begin_read()
                .is_ok_and(|rx| rx.get(META, FORMAT_KEY).is_ok());
            if !there {
                *un = None;
            }
        }
        taken
    }

    /// Writes down how large the file is in use: it takes room for what
    /// comes with the first change, which is not growing.
    fn note_size(&self, file: &Database) -> Result<()> {
        let path = self.path.as_ref().ok_or(Error::Unreadable)?;
        for _ in 0..2 {
            let size = fs::metadata(path)?.len();
            let tx = file.begin_write().map_err(other)?;
            let mut about = tx.get(META, SIZE_KEY)?.unwrap_or_default();
            about.splice(..about.len().min(8), id_key(size));
            put(&tx, META, SIZE_KEY, &about)?;
            tx.commit().map_err(other)?;
        }
        Ok(())
    }

    /// For a file no one else has open yet.
    pub(crate) fn shrink(&self) -> Result<()> {
        let path = self.path.as_ref().ok_or(Error::Unreadable)?;
        let files = self.guard().as_ref().map_or(0, |un| un.queue.len()) / Task::ALL.len();
        let mut file = self.file.write().unwrap_or_else(PoisonError::into_inner);
        shrink(&mut file, path, files as u64, now())
    }

    fn write_tx(&self) -> io::Result<WriteTransaction> {
        self.begun.fetch_add(1, Ordering::SeqCst);
        let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
        file.begin_write().map_err(other)
    }

    /// Forces every change so far to the disk.
    pub fn flush(&self) -> io::Result<()> {
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        self.force(&mut writing)
    }

    pub(crate) fn force(&self, writing: &mut Instant) -> io::Result<()> {
        self.write_tx()?.commit().map_err(other)?;
        *writing = Instant::now();
        self.unforced.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// For a change of records. Changes are forced to the disk every
    /// five seconds and every 128 changes, not one by one, and what reads
    /// or searches does not wait for that: what a crash takes is read
    /// from the images again.
    pub(crate) fn writer(&self) -> io::Result<Writer<'_>> {
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        self.force_if_due(&mut writing)?;
        Ok((writing, self.guard()))
    }

    pub(crate) fn force_if_due(&self, writing: &mut Instant) -> io::Result<()> {
        if writing.elapsed() >= FORCE_AFTER || self.unforced.load(Ordering::Relaxed) >= FORCE_EVERY
        {
            self.force(writing)?;
        }
        Ok(())
    }

    pub(crate) fn guard(&self) -> MutexGuard<'_, Option<Unlocked>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn keys(&self) -> Result<Arc<Keys>> {
        match self.guard().as_ref() {
            Some(un) => Ok(un.keys.clone()),
            None => Err(Error::Locked),
        }
    }

    pub(crate) fn reader(&self) -> io::Result<Reader> {
        let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
        Ok(Reader {
            tx: file.begin_read().map_err(other)?,
            _counted: self.readers.clone(),
        })
    }

    /// A change that is whole or not there after a crash.
    pub(crate) fn begin<'a>(&self, un: &'a mut Unlocked) -> io::Result<Write<'a>> {
        Ok(Write::new(self.unforced_tx()?, un))
    }

    /// For a change that is on the disk with the next one that is forced.
    pub(crate) fn unforced_tx(&self) -> io::Result<WriteTransaction> {
        let mut tx = self.write_tx()?;
        tx.set_durability(Durability::None);
        self.unforced.fetch_add(1, Ordering::Relaxed);
        Ok(tx)
    }

    fn head(&self) -> Result<Option<Head>> {
        match self.reader()?.get(META, HEAD_KEY)? {
            Some(bytes) => Ok(Some(
                postcard::from_bytes(&bytes).map_err(|_| Error::Unreadable)?,
            )),
            None => Ok(None),
        }
    }

    fn set_head(&self, head: Option<&Head>) -> io::Result<()> {
        let tx = self.write_tx()?;
        match head {
            Some(head) => put(
                &tx,
                META,
                HEAD_KEY,
                &postcard::to_stdvec(head).map_err(other)?,
            )?,
            None => del(&tx, META, HEAD_KEY)?,
        }
        tx.commit().map_err(other)
    }

    /// What the key is wrapped with; nothing while no key is made.
    pub fn protection(&self) -> Result<Option<Kind>> {
        Ok(self.head()?.map(|head| head.kind))
    }

    pub fn locked(&self) -> bool {
        self.guard().is_none()
    }

    /// Forgets the key. A conversion going on ends.
    pub fn lock(&self) {
        *self.waits.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.guard() = None;
    }

    pub(crate) fn waiting_key(&self) -> Option<Arc<Keys>> {
        let waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
        waits.clone()
    }
}

impl MediaDb {
    /// Makes the key and wraps it with the secret. The store is unlocked
    /// afterwards.
    pub fn init(&self, secret: &Secret, cost: Cost) -> Result<()> {
        let mut guard = self.guard();
        if self.head()?.is_some() {
            return Err(Error::Refused("a key is made already"));
        }
        // The wrapped key is written last: what fails before leaves a store
        // without one.
        let un = self.enter(Keys::new(crypt::random_key()?))?;
        self.set_head(Some(&crypt::wrap(secret, un.keys.data(), cost)?))?;
        *guard = Some(un);
        Ok(())
    }

    /// Unlocks with the secret; false when it is not the one that wraps
    /// the key. A store of format 2 is open once it is converted
    /// ([`Self::convert`]).
    pub fn unlock(&self, secret: &Secret) -> Result<bool> {
        let Some(head) = self.head()? else {
            return Err(Error::Refused("no key is made yet"));
        };
        // The slow part runs before the lock is taken: nobody waits for it.
        let Some(data) = crypt::unwrap(secret, &head) else {
            return Ok(false);
        };
        let mut guard = self.guard();
        if self.old.load(Ordering::Relaxed) {
            let keys = Arc::new(Keys::new(data));
            keys.keep_in();
            *self.waits.lock().unwrap_or_else(PoisonError::into_inner) = Some(keys);
            return Ok(true);
        }
        *guard = Some(self.enter(Keys::new(data))?);
        Ok(true)
    }

    /// Opens with the key itself: for a store that takes over the records
    /// of another.
    pub(crate) fn open_with(&self, key: &Key) -> Result<()> {
        let un = self.enter(Keys::new(key.clone()))?;
        *self.guard() = Some(un);
        Ok(())
    }

    /// Whether the secret is the one that wraps the key. Nothing is
    /// unlocked or locked by asking.
    pub fn check(&self, secret: &Secret) -> Result<bool> {
        let Some(head) = self.head()? else {
            return Ok(false);
        };
        Ok(crypt::unwrap(secret, &head).is_some())
    }

    /// What stands for this password at the key as it is wrapped now
    /// ([`crypt::PasswordKey`]).
    pub fn password_key(&self, password: &str) -> Result<crypt::PasswordKey> {
        let Some(head) = self.head()? else {
            return Err(Error::Refused("no key is made yet"));
        };
        Ok(crypt::password_key(password, &head)?)
    }

    /// Wraps the key with another secret. No record is sealed again. The
    /// earlier wrapped key leaves the file with the next [`Self::tidy`].
    pub fn rewrap(&self, secret: &Secret, cost: Cost) -> Result<()> {
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        let head = postcard::to_stdvec(&crypt::wrap(secret, un.keys.data(), cost)?);
        let tx = self.write_tx()?;
        put(&tx, META, HEAD_KEY, &head.map_err(other)?)?;
        put(&tx, META, CLEAN_NOW_KEY, &[])?;
        tx.commit().map_err(other)?;
        Ok(())
    }

    /// Reads where every work stands. The files of a refused block are not
    /// known any more; the next look at the folders takes them for new.
    pub(crate) fn enter(&self, keys: Keys) -> Result<Unlocked> {
        let mut un = Unlocked {
            keys: Arc::new(keys),
            queue: BTreeSet::new(),
            cut: HashMap::new(),
            read_as_documents: Ids::default(),
            documents: Ids::default(),
            words: words::Index::default(),
        };
        un.keys.keep_in();
        let rx = self.reader()?;
        un.words = match words::Index::load(&rx, &un.keys)? {
            Some(index) => index,
            None => self.words_anew(&un.keys)?,
        };
        let mut blocks: Vec<At> = Vec::new();
        for at in rx.keys(FILES.def)?.iter().filter_map(|key| At::of_key(key)) {
            if blocks.last() != Some(&at) {
                blocks.push(at);
            }
        }
        let mut bad = Vec::new();
        for at in blocks {
            let block = match blocks::load(&rx, &un.keys, &FILES, at)? {
                Got::Some(block) => block,
                Got::None => continue,
                Got::Bad => {
                    bad.push(at);
                    continue;
                }
            };
            for (member, entry) in block {
                let id = blocks::id(at.group, member);
                let Some(file) = FileRecord::of_bytes(&entry) else {
                    bad.push(at);
                    break;
                };
                if file.cut {
                    un.cut.insert(id, file.reading().number());
                }
                let of = file.text_of();
                un.read_as_documents.put(id, !of.ocr);
                un.documents.put(id, of.document);
                for task in Task::ALL {
                    let state = file.work(task).state.number();
                    if let Some(task) = file.own(task) {
                        un.queue.insert((task.number(), state, id));
                    }
                }
            }
        }
        drop(rx);
        if !bad.is_empty() {
            let mut w = self.begin(&mut un)?;
            for at in bad {
                w.forget_group(at.group)?;
            }
            w.commit()?;
        }
        let format = self.reader()?.get(META, FORMAT_KEY)?;
        if format.as_deref() == Some(&UNSORTED.to_be_bytes()) {
            self.sort_anew(&mut un)?;
        }
        Ok(un)
    }

    /// Makes a store of format 5 one of the present format: files that
    /// could not be opened, and PDFs read in part though their text is
    /// under the limit, wait again.
    fn sort_anew(&self, un: &mut Unlocked) -> Result<()> {
        let mut blocks = Blocks::new(self.reader()?, un.keys.clone());
        let mut again = Vec::new();
        let failed = WorkState::Failed.number();
        for &(number, _, id) in un.queue.iter().filter(|(_, state, _)| *state == failed) {
            let mut tasks = Task::ALL.into_iter().chain([Task::Text]);
            if let Some(task) = tasks.find(|task| task.number() == number)
                && let Got::Some(file) = blocks.file(id)?
                && file.work(task).reason == NOT_OPENED
            {
                again.push((id, task));
            }
        }
        let mut cut: Vec<u64> = un.cut.keys().copied().collect();
        cut.sort_unstable();
        for id in cut {
            if let Got::Some(file) = blocks.file(id)?
                && file.is_pdf()
                && let Got::Some(record) = blocks.text(id)?
                && record.text.len() + NEAR_LIMIT < MAX_WORK_TEXT
            {
                again.push((id, file.reading()));
            }
        }
        drop(blocks);
        let mut w = self.begin(un)?;
        for (id, task) in again {
            w.mark(id, task, anew)?;
        }
        put(&w.tx, META, FORMAT_KEY, &FORMAT.to_be_bytes())?;
        w.commit()?;
        Ok(())
    }

    /// The words of the texts are refused: every text waits to be indexed.
    fn words_anew(&self, keys: &Keys) -> Result<words::Index> {
        let tx = self.write_tx()?;
        for def in WORD_TABLES {
            tx.delete_table(def).map_err(other)?;
            tx.open_table(def).map_err(other)?;
        }
        words::all_wait(&tx)?;
        tx.commit().map_err(other)?;
        let rx = self.reader()?;
        words::Index::load(&rx, keys)?.ok_or(Error::Unreadable)
    }

    fn clear(&self, head: bool) -> Result<()> {
        // A conversion going on ends first.
        *self.waits.lock().unwrap_or_else(PoisonError::into_inner) = None;
        // So does a copy being made.
        self.begun.fetch_add(1, Ordering::SeqCst);
        let (mut writing, mut guard) = self.writer()?;
        if self.old.load(Ordering::Relaxed) {
            let kept = if head { None } else { self.head()? };
            return self.start_anew(kept.as_ref());
        }
        let tx = self.write_tx()?;
        for def in RECORDS {
            tx.delete_table(def).map_err(other)?;
            tx.open_table(def).map_err(other)?;
        }
        del(&tx, META, NEXT_KEY)?;
        if head {
            del(&tx, META, HEAD_KEY)?;
        }
        put(&tx, META, CLEAN_NOW_KEY, &[])?;
        tx.commit().map_err(other)?;
        match guard.as_mut() {
            Some(_) if head => *guard = None,
            Some(un) => {
                un.queue.clear();
                un.cut.clear();
                un.read_as_documents = Ids::default();
                un.documents = Ids::default();
                un.words = words::Index::default();
            }
            None => {}
        }
        if self.path.is_some() {
            // Everything is deleted either way: what fails here is done by
            // the next clean-up.
            let _ = self
                .make_copy(&mut writing, 0, now(), &|| true)
                .and_then(|begun| self.take_copy(begun, &mut guard));
        }
        Ok(())
    }

    /// Whether anything is stored, told while locked too.
    pub fn holds_records(&self) -> io::Result<bool> {
        let tx = self.reader()?;
        let records = if self.old.load(Ordering::Relaxed) {
            &crate::old::RECORDS[..]
        } else {
            &RECORDS[..]
        };
        for &def in records {
            if !tx
                .open_table(def)
                .map_err(other)?
                .is_empty()
                .map_err(other)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Deletes every record. The key stays.
    pub fn delete_all(&self) -> Result<()> {
        self.clear(false)
    }

    /// Deletes every record and the key: the way on after a lost
    /// password or key file.
    pub fn reset(&self) -> Result<()> {
        self.clear(true)
    }
}

#[cfg(test)]
impl MediaDb {
    pub(crate) fn raw(&self, def: Def, key: &[u8]) -> Option<Vec<u8>> {
        self.reader().unwrap().get(def, key).unwrap()
    }

    pub(crate) fn raw_put(&self, def: Def, key: &[u8], value: &[u8]) {
        let tx = self.write_tx().unwrap();
        put(&tx, def, key, value).unwrap();
        tx.commit().unwrap();
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

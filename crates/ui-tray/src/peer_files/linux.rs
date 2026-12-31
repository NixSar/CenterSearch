//! The files of paired computers for a file manager: as files in a folder
//! of this program, whose contents are fetched while they are read. The
//! folder is there from the first copy or drag until the program ends. The
//! program outlives its window while the files are on the clipboard.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fs_network::shown::{self, Content, Entry, Shown};

use crate::actions;
use crate::copying::reading::{Reader, Remote};
use crate::copying::{Item, Why, names};

/// Between two files a file manager is still copying, or asks what to do
/// with a name that is there; longer, and it is done.
const DONE_AFTER: Duration = Duration::from_secs(60);

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How much is being read now, and when the last reading ended.
struct Uses {
    now: usize,
    last: Option<Instant>,
    /// Copies on the clipboard, which can be pasted until the user quits.
    offered: usize,
    quitting: bool,
}

static USES: Mutex<Uses> = Mutex::new(Uses {
    now: 0,
    last: None,
    offered: 0,
    quitting: false,
});
static ENDED: Condvar = Condvar::new();

/// Something is read, for as long as this is kept.
struct Use(());

impl Use {
    fn begin() -> Self {
        lock(&USES).now += 1;
        Self(())
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        let mut uses = lock(&USES);
        uses.now -= 1;
        uses.last = Some(Instant::now());
        ENDED.notify_all();
    }
}

/// Files are on the clipboard, for as long as this is kept.
struct Offer(());

impl Offer {
    fn begin() -> Self {
        lock(&USES).offered += 1;
        Self(())
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        lock(&USES).offered -= 1;
        ENDED.notify_all();
    }
}

/// The user quits: what is on the clipboard is not waited for.
pub fn quit() {
    lock(&USES).quitting = true;
    ENDED.notify_all();
}

impl Uses {
    /// How long to wait at most before looking again; `None` when nobody
    /// reads any more, or can begin to.
    fn left(&self) -> Option<Duration> {
        if self.now > 0 || (self.offered > 0 && !self.quitting) {
            return Some(DONE_AFTER);
        }
        let left = DONE_AFTER.checked_sub(self.last?.elapsed())?;
        (!left.is_zero()).then_some(left)
    }
}

/// Whether a file manager is copying, or can by a paste.
pub fn any() -> bool {
    lock(&USES).left().is_some()
}

/// Waits until that is over.
pub fn wait() {
    let mut uses = lock(&USES);
    while let Some(left) = uses.left() {
        let waited = ENDED.wait_timeout(uses, left);
        uses = waited.unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// What is in a folder: the names here and the items there.
type Children = Arc<Vec<(String, Item)>>;

/// What the folder shows: a folder with a number for each copy or drag, the
/// items in it, and what is in those.
struct Paired {
    remote: Remote,
    known: Mutex<HashMap<String, Children>>,
}

fn named(items: Vec<Item>) -> Children {
    let mut taken = HashSet::new();
    let named = items.into_iter().map(|item| {
        let name = names::safe_name(&item.name);
        let mut free = name.clone();
        let mut n = 1;
        while !taken.insert(free.clone()) {
            n += 1;
            free = names::numbered(&name, n);
        }
        (free, item)
    });
    Arc::new(named.collect())
}

fn code(why: Why) -> io::Error {
    io::Error::from_raw_os_error(match why {
        Why::NotAllowed | Why::Program | Why::OnlineOnly => libc::EACCES,
        Why::NotAvailable => libc::ENOENT,
        Why::Locked => libc::EBUSY,
        Why::Interrupted | Why::NoSpace | Why::CannotSave | Why::NoFuse => libc::EIO,
    })
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

impl Paired {
    fn new(remote: Remote) -> Self {
        Self {
            remote,
            known: Mutex::default(),
        }
    }

    /// Shows the items in a folder of this name; their names in it.
    fn add(&self, number: u64, items: Vec<Item>) -> Vec<String> {
        let items = named(items);
        let names = items.iter().map(|(name, _)| name.clone()).collect();
        lock(&self.known).insert(number.to_string(), items);
        names
    }

    fn known(&self, folder: &str) -> Option<Children> {
        lock(&self.known).get(folder).cloned()
    }

    fn item(&self, path: &str) -> Result<Item, Why> {
        let (folder, name) = split(path);
        let children = match self.known(folder) {
            Some(children) => children,
            // A folder with a number is always known.
            None if !folder.contains('/') => return Err(Why::NotAvailable),
            None => self.children(folder)?,
        };
        let found = children.iter().find(|(n, _)| n == name);
        found.map(|(_, item)| item.clone()).ok_or(Why::NotAvailable)
    }

    /// Asks that computer what is in the folder now.
    fn children(&self, path: &str) -> Result<Children, Why> {
        let folder = self.item(path)?;
        if let Some(why) = folder.refused {
            return Err(why);
        }
        let entries = self.remote.list(&folder)?;
        let children = named(entries.iter().map(|e| folder.child(e)).collect());
        lock(&self.known).insert(path.to_owned(), children.clone());
        Ok(children)
    }

    /// The size of a chosen file is the index's until that computer is
    /// asked: a file is read no further than the size told here.
    fn sized(&self, path: &str, item: Item) -> Result<Item, Why> {
        let known = item.exact;
        let item = match self.remote.sized(item.clone()) {
            Ok(item) => item,
            Err(Why::NotAvailable) => return Err(Why::NotAvailable),
            // Said when the file is opened.
            Err(_) => return Ok(item),
        };
        if item.exact && !known {
            self.learn(path, &item);
        }
        Ok(item)
    }

    /// The size and the date are told from now on.
    fn learn(&self, path: &str, item: &Item) {
        let (folder, name) = split(path);
        if let Some(children) = lock(&self.known).get_mut(folder)
            && let Some(at) = children.iter().position(|(n, _)| n == name)
        {
            Arc::make_mut(children)[at].1 = item.clone();
        }
    }
}

fn entry(name: &str, item: &Item) -> Entry {
    Entry {
        name: name.to_owned(),
        folder: item.folder,
        size: item.size,
        modified: item.modified.0,
    }
}

impl shown::Files for Paired {
    fn look(&self, path: &str) -> io::Result<Entry> {
        let _use = Use::begin();
        if !path.contains('/') {
            self.known(path).ok_or_else(|| code(Why::NotAvailable))?;
            return Ok(Entry {
                name: path.to_owned(),
                folder: true,
                size: 0,
                modified: 0,
            });
        }
        let item = self.item(path).and_then(|item| self.sized(path, item));
        Ok(entry(split(path).1, &item.map_err(code)?))
    }

    fn list(&self, path: &str) -> io::Result<Vec<Entry>> {
        let _use = Use::begin();
        let children = match path {
            // The copies and drags are nobody's to look through.
            "" => return Ok(Vec::new()),
            _ if !path.contains('/') => self.known(path).ok_or(Why::NotAvailable),
            _ => self.children(path),
        };
        let children = children.map_err(code)?;
        Ok(children.iter().map(|(n, item)| entry(n, item)).collect())
    }

    fn open(&self, path: &str) -> io::Result<Box<dyn Content>> {
        let using = Use::begin();
        let item = self.item(path).map_err(code)?;
        if item.folder {
            return Err(io::Error::from_raw_os_error(libc::EISDIR));
        }
        let file = self.remote.open(&item).map_err(code)?;
        if file.size != item.size {
            // This reading fails, the next one goes by the new size.
            let now = Item {
                size: file.size,
                modified: file.modified,
                exact: true,
                ..item.clone()
            };
            self.learn(path, &now);
        }
        Ok(Box::new(Open {
            file,
            told: item.size,
            _use: using,
        }))
    }
}

struct Open {
    file: Reader,
    /// The size the reading program goes by.
    told: u64,
    _use: Use,
}

impl Content for Open {
    fn read(&mut self, at: u64, len: u32) -> io::Result<Vec<u8>> {
        // Another size than the one told would be cut short unnoticed.
        if self.file.size != self.told {
            return Err(code(Why::Interrupted));
        }
        let mut bytes = Vec::new();
        while bytes.len() < len as usize {
            let more = len as usize - bytes.len();
            let read = self.file.read(at + bytes.len() as u64, more);
            let read = read.map_err(code)?;
            if read.is_empty() {
                break;
            }
            bytes.extend_from_slice(read);
        }
        Ok(bytes)
    }
}

struct Showing {
    _folder: Shown,
    files: Arc<Paired>,
    point: PathBuf,
    last: u64,
}

static SHOWING: Mutex<Option<Showing>> = Mutex::new(None);

/// Shows the items as files; their paths.
fn show(items: Vec<Item>) -> io::Result<Vec<PathBuf>> {
    let mut showing = lock(&SHOWING);
    let showing = match &mut *showing {
        Some(showing) => showing,
        none => {
            // Another window's program may still be copying from its own.
            let point = shown::paired_dir().join(std::process::id().to_string());
            let files = Arc::new(Paired::new(Remote::default()));
            none.insert(Showing {
                _folder: Shown::start(&point, files.clone())?,
                files,
                point,
                last: 0,
            })
        }
    };
    showing.last += 1;
    let folder = showing.point.join(showing.last.to_string());
    let names = showing.files.add(showing.last, items);
    Ok(names.into_iter().map(|name| folder.join(name)).collect())
}

/// Takes the folder away, once no file manager copies from it.
pub fn end() {
    wait();
    drop(lock(&SHOWING).take());
}

/// Takes away what programs that ended suddenly left.
pub fn clean() {
    let left = std::fs::read_dir(shown::paired_dir());
    for left in left.into_iter().flatten().flatten() {
        let name = left.file_name();
        let runs = PathBuf::from("/proc").join(&name).exists();
        if !runs {
            shown::end(&left.path());
        }
    }
}

/// What this system lacks for it.
pub fn missing() -> Option<Why> {
    (!shown::is_possible()).then_some(Why::NoFuse)
}

/// Puts the files on the clipboard.
pub fn copy(items: Vec<Item>) -> io::Result<()> {
    actions::linux::hold_files(&show(items)?, false, Offer::begin())
}

/// What a program the files are dropped on may ask for: the types and
/// their bytes.
pub type Files = Vec<(String, Vec<u8>)>;

/// The files for a drag.
pub fn to_drag(items: Vec<Item>) -> io::Result<Files> {
    let paths = show(items)?;
    let paths: Vec<String> = paths
        .into_iter()
        .filter_map(|p| p.into_os_string().into_string().ok())
        .collect();
    Ok(actions::linux::clipboard_offers(&paths, false))
}

#[cfg(test)]
mod tests {
    use fs_network::shown::Files as _;

    use super::*;
    use crate::copying::reading::tests::{TEXT, computer, item, right};

    fn errno<T>(result: io::Result<T>) -> Option<i32> {
        result.err().and_then(|e| e.raw_os_error())
    }

    #[test]
    fn chosen_items_are_shown_with_all_that_is_in_them() {
        let c = computer(right());
        let shown = Paired::new(c.remote.clone());
        let plan = item("plan.txt", false);
        let names = shown.add(1, vec![item("docs", true), plan.clone(), plan]);
        assert_eq!(names, ["docs", "plan.txt", "plan (2).txt"]);
        assert!(c.asked.lock().unwrap().is_empty(), "nothing before a read");

        assert!(shown.look("1").unwrap().folder);
        assert!(shown.look("1/docs").unwrap().folder);
        let names: Vec<String> = shown
            .list("1/docs")
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["a.txt", "sub"]);
        let b = shown.look("1/docs/sub/b.txt").unwrap();
        assert_eq!((b.folder, b.size), (false, TEXT.len() as u64));
        let mut b = shown.open("1/docs/sub/b.txt").unwrap();
        assert_eq!(b.read(0, 100).unwrap(), TEXT);
        assert_eq!(b.read(4, 5).unwrap(), b"whole");

        assert_eq!(errno(shown.look("2")), Some(libc::ENOENT));
        assert_eq!(errno(shown.look("2/docs")), Some(libc::ENOENT));
        assert_eq!(errno(shown.look("1/docs/gone")), Some(libc::ENOENT));
    }

    #[test]
    fn a_file_that_grew_since_it_was_indexed_is_read_whole() {
        let c = computer(right());
        let shown = Paired::new(c.remote.clone());
        let old = Item {
            size: 3,
            ..item("plan.txt", false)
        };
        shown.add(1, vec![old]);
        // Opened at a size nobody told: not cut short, but refused.
        let mut early = shown.open("1/plan.txt").unwrap();
        assert_eq!(errno(early.read(0, 100)), Some(libc::EIO));
        assert_eq!(shown.look("1/plan.txt").unwrap().size, TEXT.len() as u64);
        let mut file = shown.open("1/plan.txt").unwrap();
        assert_eq!(file.read(0, 100).unwrap(), TEXT);
    }

    #[test]
    fn what_may_not_be_copied_is_refused_when_it_is_opened() {
        let c = computer(right());
        let shown = Paired::new(c.remote.clone());
        let refused = Item {
            refused: Some(Why::NotAllowed),
            ..item("plan.txt", false)
        };
        shown.add(1, vec![refused]);
        assert!(shown.look("1/plan.txt").is_ok());
        assert_eq!(errno(shown.open("1/plan.txt")), Some(libc::EACCES));
    }

    #[test]
    fn copying_is_over_a_while_after_the_last_read() {
        let uses = |now, last, offered, quitting| Uses {
            now,
            last,
            offered,
            quitting,
        };
        let reads = |now, last| uses(now, last, 0, false).left().is_some();
        assert!(!reads(0, None));
        assert!(reads(1, None));
        assert!(reads(0, Some(Instant::now())));
        let long_ago = Instant::now().checked_sub(DONE_AFTER * 2);
        assert!(!reads(0, long_ago));
        // On the clipboard: it can be pasted, until the user quits.
        assert!(uses(0, long_ago, 1, false).left().is_some());
        assert!(uses(0, long_ago, 1, true).left().is_none());
    }

    #[test]
    fn a_file_that_changes_between_two_pastes_is_pasted_again() {
        let c = computer(right());
        let shown = Paired::new(c.remote.clone());
        let old = Item {
            size: 3,
            exact: true,
            ..item("plan.txt", false)
        };
        shown.add(1, vec![old]);
        assert_eq!(shown.look("1/plan.txt").unwrap().size, 3);
        let mut file = shown.open("1/plan.txt").unwrap();
        assert_eq!(errno(file.read(0, 100)), Some(libc::EIO));
        assert_eq!(shown.look("1/plan.txt").unwrap().size, TEXT.len() as u64);
        let mut file = shown.open("1/plan.txt").unwrap();
        assert_eq!(file.read(0, 100).unwrap(), TEXT);
    }
}

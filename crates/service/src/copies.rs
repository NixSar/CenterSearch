//! Files copied between paired machines: this machine's, given to one that
//! may copy them, and another's, asked for the window, which writes them.
//! Logs hold counts and reasons: no file names, no machine names.

use std::collections::HashMap;
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use ai_runtime::hand::Refused;
use core_protocol::message::{
    FileAsk, FileRefusal, FileReply, MAX_LISTED, PeerReply, PeerRequest, Timestamp,
};
use net_peer::listing::{self, names_below};
use net_peer::sending::{NotGiven, Sending};
use net_peer::{Caller, Key};

use crate::own_files::{self, OwnFiles};
use crate::previews::{self, NotOpened};
use crate::refusals::Refusals;
use crate::requests::{self, Stop};
use crate::{Shared, sys};

/// Files given to one machine at the same time. Further ones wait.
const AT_A_TIME: usize = 4;
/// How long a folder of the index that is copied from is taken as still
/// there.
const KNOWN: Duration = Duration::from_secs(10);
/// How long a machine may take for one answer about a copy.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// How long it may take to be told that a copy is over.
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
/// A file nobody asked about for so long is closed.
const SILENCE: Duration = Duration::from_secs(60);
/// How often that is looked at.
const LOOK: Duration = Duration::from_secs(5);
/// How often a wait looks whether it is still wanted.
const NAP: Duration = Duration::from_millis(20);

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file being given to a machine.
struct Given {
    touched: Instant,
    sending: Arc<Mutex<Sending>>,
}

/// The files being given, by the machine and its number for the copy.
#[derive(Default)]
struct Files {
    given: HashMap<(Key, u64), Given>,
    /// A thread closes the silent ones; it ends with the last one.
    watched: bool,
}

impl Files {
    /// Whether the machine may begin the copy: one that is begun anew has
    /// its place already.
    fn has_room(&self, key: &Key, copy: u64) -> bool {
        let others = self.given.keys().filter(|(k, c)| k == key && *c != copy);
        others.count() < AT_A_TIME
    }
}

/// A folder of the index that is copied from.
struct Place {
    top: String,
    root: String,
    seen: Instant,
}

pub(crate) struct Copies {
    files: Mutex<Files>,
    places: Mutex<Vec<Place>>,
    refusals: Mutex<Refusals>,
}

impl Default for Copies {
    fn default() -> Self {
        Self {
            files: Mutex::default(),
            places: Mutex::default(),
            refusals: Mutex::new(Refusals::of("copies")),
        }
    }
}

impl Copies {
    /// Ends what is given to the machine with `key`.
    pub fn end_for(&self, key: &Key) {
        lock(&self.files).given.retain(|(k, _), _| k != key);
    }

    pub fn end_all(&self) {
        lock(&self.files).given.clear();
    }

    /// Whether there was room for the copy; without it nothing is begun.
    fn begin(&self, shared: &Shared, key: Key, copy: u64, sending: Sending) -> bool {
        let mut files = lock(&self.files);
        if !files.has_room(&key, copy) {
            return false;
        }
        files.given.insert(
            (key, copy),
            Given {
                touched: Instant::now(),
                sending: Arc::new(Mutex::new(sending)),
            },
        );
        if !files.watched {
            let shared = shared.peers.owner();
            let watch = thread::Builder::new()
                .name("copies".into())
                .spawn(move || close_silent(&shared));
            files.watched = watch.is_ok();
        }
        true
    }

    fn at(&self, key: &Key, copy: u64) -> Option<Arc<Mutex<Sending>>> {
        let mut files = lock(&self.files);
        let given = files.given.get_mut(&(*key, copy))?;
        given.touched = Instant::now();
        Some(given.sending.clone())
    }

    fn end(&self, key: &Key, copy: u64) {
        lock(&self.files).given.remove(&(*key, copy));
    }

    /// Closes the files silent for longer than `silence`; whether any is
    /// left.
    fn sweep(&self, silence: Duration) -> bool {
        let mut files = lock(&self.files);
        files.given.retain(|_, g| g.touched.elapsed() < silence);
        files.watched = !files.given.is_empty();
        files.watched
    }

    /// The top folder of the drive or folder worked on that `path` is in,
    /// when it may be copied: a file of the index, a folder of the index, or
    /// anything in such a folder.
    fn root_for(&self, shared: &Shared, path: &str, is_folder: bool) -> Option<String> {
        {
            let mut places = lock(&self.places);
            places.retain(|p| p.seen.elapsed() < KNOWN);
            let holds = |p: &&Place| p.top == path || names_below(&p.top, path).is_some();
            if let Some(place) = places.iter().find(holds) {
                return Some(place.root.clone());
            }
        }
        let online = requests::online(shared);
        // The longest first: a drive mounted below another one, and indexed
        // too, is the one its files are on.
        let mut volumes = shared.index.volumes();
        volumes.sort_by_key(|v| std::cmp::Reverse(v.root.len()));
        for v in volumes {
            if online.as_ref().is_some_and(|all| !all.contains(&v.id)) {
                continue;
            }
            let Some(top) = top_folder(&v.root, path, is_folder) else {
                continue;
            };
            let Some(root) = previews::root_of(shared, &top, true) else {
                continue;
            };
            lock(&self.places).push(Place {
                top,
                root: root.clone(),
                seen: Instant::now(),
            });
            return Some(root);
        }
        if is_folder {
            return None;
        }
        previews::root_of(shared, path, false)
    }
}

/// The folder directly in `root` that `path` is or is in, if any.
fn top_folder(root: &str, path: &str, is_folder: bool) -> Option<String> {
    let names = names_below(root, path)?;
    (is_folder || names.len() > 1).then(|| requests::path_of(root, names[0]))
}

fn close_silent(shared: &Weak<Shared>) {
    loop {
        thread::sleep(LOOK);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if !shared.copies.sweep(SILENCE) {
            return;
        }
    }
}

/// Why something is not given, as the other machine is told.
fn told(refused: Refused) -> FileRefusal {
    match refused {
        Refused::OnlineOnly => FileRefusal::OnlineOnly,
        Refused::InUse => FileRefusal::Locked,
        _ => FileRefusal::NotAvailable,
    }
}

fn told_of(error: &io::Error) -> FileRefusal {
    told(Refused::of(error))
}

/// A refusal as the log says it.
fn reason(why: FileRefusal) -> &'static str {
    match why {
        FileRefusal::NotAllowed => "not allowed",
        FileRefusal::NotAvailable => "not available",
        FileRefusal::OnlineOnly => "stored only in the cloud",
        FileRefusal::Locked => "locked by a program",
        FileRefusal::Interrupted => "interrupted",
    }
}

fn open(shared: &Shared, path: &str) -> Result<Sending, FileRefusal> {
    let root = shared.copies.root_for(shared, path, false);
    let root = root.ok_or(FileRefusal::NotAvailable)?;
    let opened = previews::open_in(shared, path, root.clone()).map_err(|why| match why {
        NotOpened::Refused(refused) => told(refused),
        NotOpened::Own | NotOpened::NotIndexed => FileRefusal::NotAvailable,
    })?;
    if !listing::is_on(&root, &opened.file) {
        return Err(FileRefusal::NotAvailable);
    }
    Sending::begin(opened.file).map_err(|e| told_of(&e))
}

/// Whether the folder is one of CenterSearch's own, or in one.
fn is_own_folder(own: &OwnFiles, folder: &Path) -> bool {
    // What is in such a folder is known by the separator.
    let mut inside = folder.as_os_str().to_owned();
    if !folder.to_string_lossy().ends_with(MAIN_SEPARATOR) {
        inside.push(MAIN_SEPARATOR_STR);
    }
    own.holds(Path::new(&inside))
}

/// Part of what is in a folder, without CenterSearch's own files.
fn list(shared: &Shared, path: &str, after: &str) -> Result<FileReply, FileRefusal> {
    let own = own_files::of(shared);
    if is_own_folder(&own, Path::new(path)) {
        return Err(FileRefusal::NotAvailable);
    }
    let root = shared.copies.root_for(shared, path, true);
    let root = root.ok_or(FileRefusal::NotAvailable)?;
    let listed = listing::list(&root, path, after, MAX_LISTED).map_err(|e| told_of(&e))?;
    // By another path, such as one with a drive letter of its own.
    let real = sys::real_path(&listed.folder).map_err(|e| told_of(&e))?;
    if is_own_folder(&own, &real) {
        return Err(FileRefusal::NotAvailable);
    }
    let mut entries = listed.entries;
    entries.retain(|e| {
        let is_own = |at: PathBuf| own.holds(&at) || (e.folder && is_own_folder(&own, &at));
        !is_own(Path::new(path).join(&e.name)) && !is_own(real.join(&e.name))
    });
    Ok(FileReply::Listed {
        entries,
        more: listed.more,
    })
}

/// Answers a paired machine about a copy of this machine's file. Whether it
/// may copy is looked at every time.
pub(crate) fn answer(shared: &Shared, caller: &Caller, copy: u64, ask: &FileAsk) -> FileReply {
    let copies = &shared.copies;
    if matches!(ask, FileAsk::Close) {
        copies.end(&caller.key, copy);
        return FileReply::Closed;
    }
    let reply = if caller.may_copy() {
        give(shared, &caller.key, copy, ask)
    } else {
        Err(FileRefusal::NotAllowed)
    };
    let refused = match reply {
        // Turned off while the file was read.
        Ok(_) if !caller.may_copy() => FileRefusal::NotAllowed,
        Ok(reply) => return reply,
        Err(why) => why,
    };
    copies.end(&caller.key, copy);
    lock(&copies.refusals).note(shared, reason(refused));
    FileReply::Refused(refused)
}

fn give(shared: &Shared, key: &Key, copy: u64, ask: &FileAsk) -> Result<FileReply, FileRefusal> {
    let copies = &shared.copies;
    match ask {
        FileAsk::Open { path } => {
            if !lock(&copies.files).has_room(key, copy) {
                return Ok(FileReply::Wait);
            }
            let sending = open(shared, path)?;
            let reply = FileReply::Opened {
                size: sending.size(),
                modified: Timestamp(sending.modified()),
            };
            let begun = copies.begin(shared, *key, copy, sending);
            Ok(if begun { reply } else { FileReply::Wait })
        }
        FileAsk::Piece { offset } => {
            let sending = copies.at(key, copy).ok_or(FileRefusal::Interrupted)?;
            let piece = lock(&sending).piece(*offset);
            match piece {
                Ok((bytes, end)) => Ok(FileReply::Piece { bytes, end }),
                Err(NotGiven::Changed | NotGiven::OutOfOrder) => Err(FileRefusal::Interrupted),
                Err(NotGiven::Unreadable(e)) => Err(told_of(&e)),
            }
        }
        FileAsk::List { path, after } => list(shared, path, after),
        FileAsk::Close => Ok(FileReply::Closed),
    }
}

/// Asks the paired machine `machine` about a copy of its file. `stop` ends
/// the wait.
pub(crate) fn ask(
    shared: &Shared,
    machine: &str,
    copy: u64,
    ask: FileAsk,
    stop: &Stop,
) -> FileReply {
    ask_within(shared, machine, copy, ask, ANSWER_LIMIT, &|| stop.is_told())
}

/// Tells the machine that a copy is over.
pub(crate) fn close(shared: &Shared, machine: &str, copy: u64) {
    ask_within(shared, machine, copy, FileAsk::Close, CLOSE_LIMIT, &|| {
        false
    });
}

fn ask_within(
    shared: &Shared,
    machine: &str,
    copy: u64,
    ask: FileAsk,
    limit: Duration,
    stop: &dyn Fn() -> bool,
) -> FileReply {
    let req = PeerRequest::File { id: 0, copy, ask };
    let job = shared
        .peers
        .with_node(|n| (n.key_of(machine).is_some(), n.ask_job(machine, &req)));
    let job = match job {
        // Sharing is off, or the machine is no longer paired.
        None | Some((false, _)) => return FileReply::Refused(FileRefusal::NotAvailable),
        Some((true, None)) => return FileReply::NoAnswer,
        Some((true, Some(job))) => job,
    };
    let (send, answer) = mpsc::channel();
    let asked = thread::Builder::new()
        .name("copy-ask".into())
        .spawn(move || {
            let _ = send.send(job.run(limit));
        });
    if asked.is_err() {
        return FileReply::NoAnswer;
    }
    loop {
        match answer.recv_timeout(NAP) {
            Ok(Some(PeerReply::File { reply, .. })) => return reply,
            Err(RecvTimeoutError::Timeout) if !stop() => {}
            _ => return FileReply::NoAnswer,
        }
    }
}

/// The folder of the files opened from other machines. The window makes a
/// folder in it for each file.
pub(crate) fn opened_folder(data: &Path) -> PathBuf {
    data.join(core_protocol::message::OPENED_FOLDER)
}

/// Deletes what was opened from other machines. A file that a program still
/// has open stays until the next start.
pub(crate) fn empty_opened(data: &Path) -> io::Result<()> {
    let folder = opened_folder(data);
    match fs::symlink_metadata(&folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        // Not made by the window: nothing is deleted through a link.
        Ok(meta) if !meta.is_dir() => return Ok(()),
        Ok(_) => {}
    }
    let mut failed = Ok(());
    for inner in fs::read_dir(&folder)? {
        let inner = inner?;
        if inner.file_type()?.is_dir()
            && let Err(e) = delete_opened(&inner.path())
        {
            failed = Err(e);
        }
    }
    failed
}

/// Deletes the folder of one opened file.
fn delete_opened(folder: &Path) -> io::Result<()> {
    for file in fs::read_dir(folder)? {
        let file = file?;
        // Windows deletes no read-only file.
        #[cfg(windows)]
        if file.file_type()?.is_file() {
            let mut rights = file.metadata()?.permissions();
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "on Windows it is an attribute, not everyone's right to write"
            )]
            rights.set_readonly(false);
            fs::set_permissions(file.path(), rights)?;
        }
        #[cfg(not(windows))]
        let _ = file;
    }
    fs::remove_dir_all(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let name = format!("centersearch-copies-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn opened_files_are_deleted_and_nothing_else() {
        let data = folder("opened");
        assert!(empty_opened(&data).is_ok(), "nothing was opened yet");
        let one = opened_folder(&data).join("0123456789abcdef");
        fs::create_dir_all(&one).unwrap();
        let file = one.join("plan.txt");
        fs::write(&file, "plan").unwrap();
        let mut rights = fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&file, rights).unwrap();
        fs::write(data.join("index"), "kept").unwrap();

        empty_opened(&data).unwrap();
        assert!(!one.exists());
        assert!(data.join("index").exists());
        fs::remove_dir_all(data).unwrap();
    }

    /// Gives the file at `path` to the machine with `key`.
    fn give_file(copies: &Copies, path: &Path, key: Key, copy: u64) {
        let sending = Sending::begin(fs::File::open(path).unwrap()).unwrap();
        let given = Given {
            touched: Instant::now(),
            sending: Arc::new(Mutex::new(sending)),
        };
        lock(&copies.files).given.insert((key, copy), given);
    }

    #[test]
    fn a_silent_copy_is_closed_and_another_one_is_not_ended_by_an_old_number() {
        let data = folder("silent");
        let path = data.join("a");
        fs::write(&path, "text").unwrap();
        let copies = Copies::default();
        let key = [1; 32];
        give_file(&copies, &path, key, 2);
        copies.end(&key, 1);
        assert!(copies.at(&key, 1).is_none());
        assert!(copies.at(&key, 2).is_some());
        assert!(copies.sweep(Duration::from_secs(60)));
        assert!(!copies.sweep(Duration::ZERO));
        assert!(copies.at(&key, 2).is_none());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_machine_is_given_a_few_files_at_a_time() {
        let data = folder("room");
        let path = data.join("a");
        fs::write(&path, "text").unwrap();
        let copies = Copies::default();
        let (key, other) = ([1; 32], [2; 32]);
        let room = |key: &Key, copy| lock(&copies.files).has_room(key, copy);
        for copy in 0..AT_A_TIME as u64 {
            assert!(room(&key, copy));
            give_file(&copies, &path, key, copy);
        }
        assert!(!room(&key, 9));
        assert!(room(&key, 1), "begun anew");
        assert!(room(&other, 9));
        copies.end(&key, 0);
        assert!(room(&key, 9));
        copies.end_for(&key);
        assert!(lock(&copies.files).given.is_empty());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_folder_directly_in_the_root_stands_for_what_is_in_it() {
        let path = |names: &[&str]| names.join(MAIN_SEPARATOR_STR);
        let root = path(&["", "data"]);
        let top = |names: &[&str], is_folder| top_folder(&root, &path(names), is_folder);
        let photos = Some(path(&["", "data", "photos"]));
        assert_eq!(top(&["", "data", "photos", "a", "b.jpg"], false), photos);
        assert_eq!(top(&["", "data", "photos"], true), photos);
        assert_eq!(top(&["", "data", "b.jpg"], false), None);
        assert_eq!(top(&["", "data"], true), None);
        assert_eq!(top(&["", "data", "..", "x"], true), None);
    }
}

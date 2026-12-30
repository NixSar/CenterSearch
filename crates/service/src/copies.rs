//! Files copied between paired machines: this machine's, given to one that
//! may copy them, and another's, asked for the window, which writes them.
//! Logs hold counts and reasons: no file names, no machine names.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use ai_runtime::hand::Refused;
use core_protocol::message::{FileAsk, FileReply, PeerReply, PeerRequest, Timestamp};
use net_peer::sending::{NotGiven, Sending};
use net_peer::{Caller, Key};

use crate::previews::{self, NotOpened};
use crate::requests::Stop;
use crate::{Shared, peers};

const NOT_ALLOWED: &str = "That computer does not allow copying files. Turn on \"Allow copying \
     files\" for this computer in Settings > Network there.";
const NOT_INDEXED: &str = "The file is not in the index of that computer, or its drive is not \
     connected there. Search again.";
const NOT_OPENED: &str = "That computer could not open the file. Check that its drive is \
     connected there and that CenterSearch may open it.";
const NOT_READ: &str = "That computer could not read the file. Check the drive the file is on.";
const OWN_FILE: &str = "This is one of CenterSearch's own files, which are not copied.";
const CHANGED: &str = "The file changed while it was copied. Copy it again.";
const OVER: &str = "The copy was interrupted for too long. Copy the file again.";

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
    copy: u64,
    touched: Instant,
    sending: Arc<Mutex<Sending>>,
}

/// The files being given, one to each machine.
#[derive(Default)]
struct Files {
    given: HashMap<Key, Given>,
    /// A thread closes the silent ones; it ends with the last one.
    watched: bool,
}

#[derive(Default)]
pub(crate) struct Copies {
    files: Mutex<Files>,
}

impl Copies {
    /// Ends what is given to the machine with `key`.
    pub fn end_for(&self, key: &Key) {
        lock(&self.files).given.remove(key);
    }

    pub fn end_all(&self) {
        lock(&self.files).given.clear();
    }

    fn begin(&self, shared: &Shared, key: Key, copy: u64, sending: Sending) {
        let mut files = lock(&self.files);
        files.given.insert(
            key,
            Given {
                copy,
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
    }

    fn at(&self, key: &Key, copy: u64) -> Option<Arc<Mutex<Sending>>> {
        let mut files = lock(&self.files);
        let given = files.given.get_mut(key).filter(|g| g.copy == copy)?;
        given.touched = Instant::now();
        Some(given.sending.clone())
    }

    fn end(&self, key: &Key, copy: u64) {
        let mut files = lock(&self.files);
        if files.given.get(key).is_some_and(|g| g.copy == copy) {
            files.given.remove(key);
        }
    }

    /// Closes the files silent for longer than `silence`; whether any is
    /// left.
    fn sweep(&self, silence: Duration) -> bool {
        let mut files = lock(&self.files);
        files.given.retain(|_, g| g.touched.elapsed() < silence);
        files.watched = !files.given.is_empty();
        files.watched
    }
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

/// Why a file is not opened for a copy, as the other machine's user reads
/// it.
fn not_opened(why: NotOpened) -> &'static str {
    match why {
        NotOpened::Own => OWN_FILE,
        NotOpened::NotIndexed => NOT_INDEXED,
        NotOpened::Refused(refused) => match refused {
            Refused::Link => "The file is reached through a link, which is not followed.",
            Refused::OnlineOnly => {
                "The file is only online on that computer. Open it there to download it, then \
                 copy it."
            }
            Refused::NotAFile => "Only files are copied, not folders.",
            Refused::Gone => "The file is no longer there.",
            Refused::NoAccess => "CenterSearch on that computer has no access to this file.",
            Refused::InUse => {
                "The file is in use by a program on that computer. Close it there, then copy \
                 the file again."
            }
            _ => NOT_OPENED,
        },
    }
}

/// Answers a paired machine about a copy of this machine's file. Whether it
/// may copy is looked at every time.
pub(crate) fn answer(shared: &Shared, caller: &Caller, copy: u64, ask: &FileAsk) -> FileReply {
    let refused = |why: &str| {
        shared.copies.end(&caller.key, copy);
        shared.log.info(format!("a copy was refused: {why}"));
        FileReply::Refused(why.to_owned())
    };
    if matches!(ask, FileAsk::Close) {
        shared.copies.end(&caller.key, copy);
        return FileReply::Closed;
    }
    if !caller.may_copy() {
        return refused(NOT_ALLOWED);
    }
    let reply = match ask {
        FileAsk::Open { path } => {
            let opened = match previews::open_indexed(shared, path) {
                Ok(opened) => opened,
                Err(why) => return refused(not_opened(why)),
            };
            let Ok(sending) = Sending::begin(opened.file) else {
                return refused(NOT_READ);
            };
            let reply = FileReply::Opened {
                size: sending.size(),
                modified: Timestamp(sending.modified()),
            };
            shared.copies.begin(shared, caller.key, copy, sending);
            reply
        }
        FileAsk::Piece { offset } => {
            let Some(sending) = shared.copies.at(&caller.key, copy) else {
                return refused(OVER);
            };
            let piece = lock(&sending).piece(*offset);
            match piece {
                Ok((bytes, end)) => FileReply::Piece { bytes, end },
                Err(NotGiven::Changed) => return refused(CHANGED),
                Err(NotGiven::OutOfOrder) => return refused(OVER),
                Err(NotGiven::Unreadable(_)) => return refused(NOT_READ),
            }
        }
        FileAsk::Close => FileReply::Closed,
    };
    // Turned off while the file was read.
    if caller.may_copy() {
        reply
    } else {
        refused(NOT_ALLOWED)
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
        None => return FileReply::Refused(peers::OFF.into()),
        Some((false, _)) => return FileReply::Refused(peers::NOT_PAIRED.into()),
        Some((true, None)) => return FileReply::NoAnswer(peers::NOT_THERE.into()),
        Some((true, Some(job))) => job,
    };
    let none = || FileReply::NoAnswer(peers::NO_ANSWER.into());
    let (send, answer) = mpsc::channel();
    let asked = thread::Builder::new()
        .name("copy-ask".into())
        .spawn(move || {
            let _ = send.send(job.run(limit));
        });
    if asked.is_err() {
        return none();
    }
    loop {
        match answer.recv_timeout(NAP) {
            Ok(Some(PeerReply::File { reply, .. })) => return reply,
            Err(RecvTimeoutError::Timeout) if !stop() => {}
            _ => return none(),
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

    #[test]
    fn a_silent_copy_is_closed_and_another_one_is_not_ended_by_an_old_number() {
        let data = folder("silent");
        let path = data.join("a");
        fs::write(&path, "text").unwrap();
        let copies = Copies::default();
        let key = [1; 32];
        let sending = Sending::begin(fs::File::open(&path).unwrap()).unwrap();
        lock(&copies.files).given.insert(
            key,
            Given {
                copy: 2,
                touched: Instant::now(),
                sending: Arc::new(Mutex::new(sending)),
            },
        );
        copies.end(&key, 1);
        assert!(copies.at(&key, 1).is_none());
        assert!(copies.at(&key, 2).is_some());
        assert!(copies.sweep(Duration::from_secs(60)));
        assert!(!copies.sweep(Duration::ZERO));
        assert!(copies.at(&key, 2).is_none());
        fs::remove_dir_all(data).unwrap();
    }
}

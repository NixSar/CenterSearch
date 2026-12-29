//! Answers what the CenterSearch of an allowed user asks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use channel::{Connection, Framed, Listener};
use core_protocol::ProtocolError;
use fs_generic::{Place, Report, Scan, Watching};
use fs_ntfs::{File, Now, Source};

use crate::place::{check_below, check_folder};
use crate::proto::{Answer, Ask, Failure, Plugin, Secret, VERSION, pieces};

/// Seals the keys of users, so that only the same user gets them back.
pub trait Vault: Send + Sync {
    fn seal(&self, user: &str, secret: &[u8]) -> io::Result<Vec<u8>>;
    fn unseal(&self, user: &str, sealed: &[u8]) -> io::Result<Vec<u8>>;
}

/// Says whether a user is allowed.
pub type Allows = dyn Fn(&str) -> bool + Send + Sync;

/// Starts the CenterSearch of a user.
pub type Starts = dyn Fn(&str) -> io::Result<()> + Send + Sync;

/// Starts a plugin of a user in the session the user is signed in to, and
/// gives its process as a handle of the program at the other end; `None`: the
/// user is not signed in.
pub type StartsPlugin = dyn Fn(&str, &Connection, &Plugin) -> io::Result<Option<u64>> + Send + Sync;

pub struct Server {
    /// The top folder of the drive the system is on.
    pub system: PathBuf,
    pub allows: Box<Allows>,
    pub vault: Box<dyn Vault>,
    pub start: Box<Starts>,
    pub plugin: Box<StartsPlugin>,
    /// Ends every answer and [`Server::run`].
    pub stop: Arc<AtomicBool>,
}

/// How long a program has to say hello.
const HELLO: Duration = Duration::from_secs(5);
/// How often a user is looked up again while the connection lasts.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// How often a long answer looks whether it is still wanted.
const STEP: Duration = Duration::from_millis(50);
/// Connections at the same time.
const MOST: usize = 512;
/// The same for one user, so that nobody keeps the others out.
const MOST_OF_ONE: usize = 64;

/// How many connections each user has open.
type Open = Mutex<HashMap<String, usize>>;

/// Why a connection ends.
type Ended = Result<(), ProtocolError>;

impl Server {
    /// Answers whoever connects until [`Server::stop`] is set and the
    /// listener woken; then waits for the connections to end.
    pub fn run(&self, listener: &Listener) -> io::Result<()> {
        let open = AtomicU64::new(0);
        let of_users = Open::default();
        thread::scope(|s| {
            while !self.stop.load(Ordering::SeqCst) {
                let Ok(conn) = listener.accept() else {
                    thread::sleep(STEP);
                    continue;
                };
                if self.stop.load(Ordering::SeqCst) || open.load(Ordering::SeqCst) >= MOST as u64 {
                    continue;
                }
                open.fetch_add(1, Ordering::SeqCst);
                let (open, of_users) = (&open, &of_users);
                s.spawn(move || {
                    // An error is the other side's: its connection ends.
                    let _ = self.serve_one_of(of_users, conn);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Ok(())
    }

    /// Answers one connection, unless its user has too many already.
    fn serve_one_of(&self, open: &Open, conn: Connection) -> Ended {
        let user = conn.user()?;
        let count = |change: fn(usize) -> usize| {
            let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
            let now = change(open.get(&user).copied().unwrap_or(0));
            match now {
                0 => open.remove(&user),
                _ => open.insert(user.clone(), now),
            };
            now
        };
        let done = match count(|n| n + 1) > MOST_OF_ONE {
            true => Ok(()),
            false => self.serve(conn, &user),
        };
        count(|n| n.saturating_sub(1));
        done
    }

    /// Answers one connection until it closes.
    fn serve(&self, mut conn: Connection, user: &str) -> Ended {
        conn.set_abort(self.stop.clone());
        let mut link = Framed::<Ask>::new(conn);
        if !matches!(link.wait(HELLO)?, Ask::Hello { .. }) {
            return Err(ProtocolError::Invalid("no hello"));
        }
        if link.connection().sender()? != user {
            return Err(ProtocolError::Invalid("another user's connection"));
        }
        if !(self.allows)(user) {
            return link.send(&Answer::NotAllowed);
        }
        link.send(&Answer::Hello { version: VERSION })?;
        let mut looked = Instant::now();
        let mut drive: Option<Box<dyn Source>> = None;
        while !self.stop.load(Ordering::SeqCst) {
            let ask = match link.wait_brisk(LOOK_AGAIN) {
                Ok(ask) => Some(ask),
                Err(ProtocolError::Io(e)) if e.kind() == io::ErrorKind::TimedOut => None,
                Err(ProtocolError::Closed) => return Ok(()),
                Err(e) => return Err(e),
            };
            if looked.elapsed() >= LOOK_AGAIN {
                if !(self.allows)(user) {
                    return link.send(&Answer::NotAllowed);
                }
                looked = Instant::now();
            }
            if let Some(ask) = ask {
                self.answer(&mut link, user, &mut drive, ask)?;
            }
        }
        Ok(())
    }

    fn answer(
        &self,
        link: &mut Framed<Ask>,
        user: &str,
        drive: &mut Option<Box<dyn Source>>,
        ask: Ask,
    ) -> Ended {
        let answer = match ask {
            Ask::Hello { .. } => return Err(ProtocolError::Invalid("a second hello")),
            Ask::Stop => {
                *drive = None;
                Ok(Answer::Done)
            }
            Ask::List { place, dir } => match in_place(&place, &dir) {
                Ok(()) => return self.list(link, &place, &dir),
                Err(e) => Err(e),
            },
            Ask::Watch { place, how } => match check_folder(&place.root) {
                Ok(()) => return self.watch(link, &place, &how),
                Err(e) => Err(e),
            },
            Ask::Look { place, path } => check_folder(&place.root)
                .and_then(|()| check_below(&place.root, &path))
                .and_then(|()| place.look(&path))
                .map(Answer::Seen),
            Ask::Readable { dir } => Ok(Answer::Readable(
                check_folder(&dir).is_ok() && fs::read_dir(&dir).is_ok(),
            )),
            Ask::Open { root } => check_folder(&root)
                .and_then(|()| fs_ntfs::device::open(&root))
                .map(|open| {
                    *drive = Some(Box::new(open));
                    Answer::Done
                }),
            Ask::Start => (self.start)(user).map(|()| Answer::Done),
            Ask::Plugin(plugin) => (self.plugin)(user, link.connection(), &plugin)
                .map(|process| process.map_or(Answer::NotSignedIn, Answer::Process)),
            Ask::Seal(secret) => self.vault.seal(user, &secret.0).map(Answer::Sealed),
            Ask::Unseal(sealed) => {
                let secret = self.vault.unseal(user, &sealed);
                secret.map(|secret| Answer::Secret(Secret(secret)))
            }
            of_drive => match drive.as_deref() {
                Some(drive) => return self.of_drive(link, drive, of_drive),
                None => Err(io::Error::other("no drive is open")),
            },
        };
        reply(link, answer)
    }

    /// The questions about the drive opened before.
    fn of_drive(&self, link: &mut Framed<Ask>, drive: &dyn Source, ask: Ask) -> Ended {
        let answer = match ask {
            Ask::Files => drive.files().map(Answer::Number),
            Ask::Number { folder } => check_folder(&folder)
                .and_then(|()| drive.number(&folder))
                .map(Answer::Number),
            Ask::Journal => drive.journal().map(|(now, new)| Answer::Journal(now, new)),
            Ask::Changes { at } => drive.changes(at).map(Answer::Changes),
            Ask::Records { numbers } => match drive.records(&numbers) {
                Ok(records) => {
                    return send_all(
                        link,
                        pieces(records, now_size),
                        Answer::Records,
                        Answer::Done,
                    );
                }
                Err(e) => Err(e),
            },
            Ask::Folders => match self.until_stopped(link, |stopped| drive.folders(stopped))? {
                Some(Ok(all)) => {
                    return send_all(link, pieces(all, |_| 20), Answer::Pairs, Answer::Done);
                }
                Some(Err(e)) => Err(e),
                None => return link.send(&Answer::Done),
            },
            Ask::Table => match self.until_stopped(link, |stopped| drive.table(stopped))? {
                Some(Ok(table)) => {
                    let (files, damaged) = table.into_parts();
                    let end = Answer::Damaged(damaged);
                    return send_all(link, pieces(files, file_size), Answer::Table, end);
                }
                Some(Err(e)) => Err(e),
                None => return link.send(&Answer::Done),
            },
            _ => return Err(ProtocolError::Invalid("not a question about a drive")),
        };
        reply(link, answer)
    }

    /// Does `work`, which asks now and then whether it is to stop; `None`
    /// once the other side stopped it.
    fn until_stopped<T>(
        &self,
        link: &mut Framed<Ask>,
        work: impl FnOnce(&dyn Fn() -> bool) -> T,
    ) -> Result<Option<T>, ProtocolError> {
        let state = RefCell::new((link, Ok(false)));
        let stopped = || {
            let (link, told) = &mut *state.borrow_mut();
            if matches!(told, Ok(false)) {
                *told = stop_asked(link);
            }
            !matches!(told, Ok(false)) || self.stop.load(Ordering::SeqCst)
        };
        let done = work(&stopped);
        let (_, told) = state.into_inner();
        Ok((!told?).then_some(done))
    }

    fn list(&self, link: &mut Framed<Ask>, place: &Place, dir: &std::path::Path) -> Ended {
        let keys = AtomicU64::new(1);
        let stop = Arc::new(AtomicBool::new(false));
        let mut told = Ok(false);
        let scan = thread::scope(|s| {
            let scan = s.spawn(|| place.list(&self.system, dir, &keys, stop.clone()));
            let mut last = Instant::now();
            while !scan.is_finished() {
                thread::sleep(Duration::from_millis(1).max(last.elapsed().min(STEP) / 4));
                if matches!(told, Ok(false)) && last.elapsed() >= STEP {
                    last = Instant::now();
                    let found = Answer::Found(keys.load(Ordering::Relaxed) - 1);
                    told = link.send(&found).and_then(|()| stop_asked(link));
                }
                if !matches!(told, Ok(false)) || self.stop.load(Ordering::SeqCst) {
                    stop.store(true, Ordering::SeqCst);
                }
            }
            scan.join()
        });
        if told? {
            return link.send(&Answer::Done);
        }
        let Ok(scan) = scan else {
            return reply(
                link,
                Err(io::Error::other("the folder could not be listed")),
            );
        };
        let Scan {
            entries,
            skipped,
            unread,
            unnamed,
            lost,
        } = scan;
        for piece in pieces(entries, |e| 64 + e.name.len()) {
            link.send(&Answer::Entries(piece))?;
        }
        let end = Answer::Listed {
            skipped,
            unnamed,
            lost,
        };
        let unread = pieces(unread, |p| 8 + p.as_os_str().len());
        send_all(link, unread, Answer::Unread, end)
    }

    fn watch(&self, link: &mut Framed<Ask>, place: &Place, how: &Watching) -> Ended {
        let stop = AtomicBool::new(false);
        let ended = thread::scope(|s| {
            let (tx, rx) = mpsc::channel::<Report>();
            let stop = &stop;
            let watch = s.spawn(move || {
                let mut tell = |report| drop(tx.send(report));
                place.watch(&self.system, how, &mut tell, stop)
            });
            let told = loop {
                match rx.recv_timeout(STEP) {
                    Ok(first) => {
                        let mut all = vec![first];
                        all.extend(rx.try_iter().take(9_999));
                        if let Err(e) = link.send(&Answer::Reports(all)) {
                            break Err(e);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break Ok(false),
                }
                match stop_asked(link) {
                    Ok(false) if !self.stop.load(Ordering::SeqCst) => {}
                    told => break told,
                }
            };
            stop.store(true, Ordering::SeqCst);
            let watched = watch
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("the watch ended")));
            told.map(|told| (told, watched))
        });
        match ended? {
            (true, _) | (_, Ok(())) => link.send(&Answer::Done),
            (false, Err(e)) => reply(link, Err(e)),
        }
    }
}

fn in_place(place: &Place, dir: &std::path::Path) -> io::Result<()> {
    check_folder(&place.root)?;
    if dir == place.root {
        return Ok(());
    }
    check_below(&place.root, dir)?;
    check_folder(dir)
}

/// Whether the other side asked for the answer under way to end; nothing
/// else may be asked meanwhile.
fn stop_asked(link: &mut Framed<Ask>) -> Result<bool, ProtocolError> {
    match link.poll()? {
        Some(Ask::Stop) => Ok(true),
        Some(_) => Err(ProtocolError::Invalid("asked while answering")),
        None if link.is_closed() => Err(ProtocolError::Closed),
        None => Ok(false),
    }
}

fn reply(link: &mut Framed<Ask>, answer: io::Result<Answer>) -> Ended {
    link.send(&answer.unwrap_or_else(|e| Answer::Failed(Failure::from(e))))
}

/// Sends `all` piece by piece, then `end`.
fn send_all<T>(
    link: &mut Framed<Ask>,
    all: impl Iterator<Item = Vec<T>>,
    answer: impl Fn(Vec<T>) -> Answer,
    end: Answer,
) -> Ended {
    for piece in all {
        link.send(&answer(piece))?;
    }
    link.send(&end)
}

fn names_size(names: &[fs_ntfs::record::Name]) -> usize {
    let size = |n: &fs_ntfs::record::Name| 12 + n.name.as_ref().map_or(0, String::len);
    names.iter().map(size).sum()
}

fn now_size(now: &Now) -> usize {
    match now {
        Now::Is(record) => 64 + names_size(&record.names),
        Now::Gone | Now::Damaged => 1,
    }
}

fn file_size(file: &File) -> usize {
    40 + file
        .names()
        .map(|n| names_size(std::slice::from_ref(n)))
        .sum::<usize>()
}

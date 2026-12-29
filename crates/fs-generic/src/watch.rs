//! Change reports from the operating system, as paths relative to the
//! drive's top folder.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::names::{Names, Place, Report, Watching};
use crate::{Config, Stats};

/// One reported change. Paths are relative to the watched folder, folder
/// names joined by the system's separator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Added(String),
    Removed(String),
    Modified(String),
    /// A rename or move within the drive: the old path, followed by
    /// [`Event::RenamedNew`] with the new one.
    RenamedOld(String),
    RenamedNew(String),
    /// Reports were lost; the drive must be scanned again.
    Overflow,
    /// (Linux) A folder that appeared while watching could not be read, so
    /// changes below it are not followed.
    Unwatched(String),
    /// (Linux) A folder that could not be read can be read now: what it
    /// holds is to be listed, and changes below it are followed.
    Readable(String),
    /// (Linux) A folder past the system's watch limit, to be listed afresh
    /// with what it holds: its changes are not reported.
    Relist(String),
    /// The watch ended with an error, for example the drive was removed.
    Failed(String),
}

/// (Linux) How a drive's changes are followed. Normally the first way that
/// works, in this order; [`Config::watch_way`] can set one, for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchWay {
    /// One fanotify mark for the whole file system: no limit on folders.
    /// Needs root and Linux 5.17; not every file system allows it.
    FileSystem,
    /// A fanotify mark per folder, inotify for the folders fanotify cannot
    /// mark.
    FolderMarks,
    /// An inotify watch per folder.
    Inotify,
}

/// Watches a folder and everything below it on its own thread, sending
/// events until stopped or failed.
pub(crate) struct Watcher {
    /// Says once that every folder is watched, or why not.
    placed: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// How long one wait for reports lasts before the stop flag is checked.
const WAIT_MS: u32 = 200;

impl Watcher {
    /// `buffer_bytes`: room for reports between two reads (Windows). The
    /// number of folders past the watch limits goes to `stats` (Linux). The
    /// folders are watched once [`Watcher::wait_placed`] says so.
    pub(crate) fn start(
        root: &Path,
        buffer_bytes: usize,
        tx: Sender<Event>,
        config: &Config,
        stats: Arc<Stats>,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (placed_tx, placed) = mpsc::channel();
        let thread = imp::start(
            root.to_path_buf(),
            buffer_bytes,
            tx,
            placed_tx,
            stop.clone(),
            config,
            stats,
        )?;
        Ok(Self {
            placed,
            stop,
            thread: Some(thread),
        })
    }

    /// The same, watched by another program.
    pub(crate) fn through(
        names: Arc<dyn Names>,
        place: Place,
        how: Watching,
        tx: Sender<Event>,
        stats: Arc<Stats>,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (placed_tx, placed) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("fs-generic watch".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    let mut tell = |report| match report {
                        Report::Event(e) => drop(tx.send(e)),
                        Report::Placed(p) => drop(placed_tx.send(p)),
                        Report::Unwatched(n) => stats.unwatched.store(n, Ordering::Relaxed),
                        Report::Way(way) => stats.set_watch_way(way),
                    };
                    let stopped = || stop.load(Ordering::Relaxed);
                    if let Err(e) = names.watch(&place, &how, &mut tell, &stopped) {
                        let _ = placed_tx.send(Err(e.to_string()));
                        let _ = tx.send(Event::Failed(e.to_string()));
                    }
                }
            })?;
        Ok(Self {
            placed,
            stop,
            thread: Some(thread),
        })
    }

    /// Waits until every folder is watched, so a scan started then misses
    /// no change. The error says why the watch ended; `None` when
    /// `stop` was set first.
    pub(crate) fn wait_placed(&self, stop: &AtomicBool) -> Option<Result<(), String>> {
        while !stop.load(Ordering::Relaxed) {
            match self
                .placed
                .recv_timeout(Duration::from_millis(WAIT_MS.into()))
            {
                Ok(placed) => return Some(placed),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Some(Err("change reports stopped".to_owned()));
                }
            }
        }
        None
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::sys::{DirWatch, Reported};

    const ADDED: u32 = 1;
    const REMOVED: u32 = 2;
    const MODIFIED: u32 = 3;
    const RENAMED_OLD: u32 = 4;
    const RENAMED_NEW: u32 = 5;

    pub(super) fn start(
        root: PathBuf,
        buffer_bytes: usize,
        tx: Sender<Event>,
        placed: Sender<Result<(), String>>,
        stop: Arc<AtomicBool>,
        // One watch covers the whole drive: no limit to reach.
        config: &Config,
        _stats: Arc<Stats>,
    ) -> io::Result<JoinHandle<()>> {
        let mut watch = DirWatch::open(&root, buffer_bytes)?;
        let hook = config.thread_hook.clone();
        thread::Builder::new()
            .name("fs-generic watch".into())
            .spawn(move || {
                let _hooked = hook.as_ref().map(|h| (h.0)());
                // Windows notes changes from the first read on, and ends a
                // read with the thread that began it: begun here, before the
                // folder counts as watched.
                let begun = watch.begin().map_err(|e| e.to_string());
                let failed = begun.is_err();
                if placed.send(begun).is_err() || failed {
                    return;
                }
                while !stop.load(Ordering::Relaxed) {
                    let sent = match watch.wait(WAIT_MS) {
                        Ok(Reported::Nothing) => true,
                        Ok(Reported::Overflow) => tx.send(Event::Overflow).is_ok(),
                        Ok(Reported::Bytes(n)) => parse(&watch.bytes(n))
                            .into_iter()
                            .all(|e| tx.send(e).is_ok()),
                        Err(e) => {
                            let _ = tx.send(Event::Failed(e.to_string()));
                            false
                        }
                    };
                    if !sent {
                        break;
                    }
                }
            })
    }

    /// Reads FILE_NOTIFY_INFORMATION records: next-record offset, action,
    /// name length in bytes, then the name in UTF-16.
    pub(crate) fn parse(buf: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        let mut at = 0usize;
        let u32_at = |i: usize| -> Option<u32> {
            Some(u32::from_le_bytes(buf.get(i..i + 4)?.try_into().ok()?))
        };
        while let (Some(next), Some(action), Some(len)) =
            (u32_at(at), u32_at(at + 4), u32_at(at + 8))
        {
            let Some(name) = buf.get(at + 12..at + 12 + len as usize) else {
                break;
            };
            let units: Vec<u16> = name
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let path = String::from_utf16_lossy(&units);
            out.push(match action {
                ADDED => Event::Added(path),
                REMOVED => Event::Removed(path),
                MODIFIED => Event::Modified(path),
                RENAMED_OLD => Event::RenamedOld(path),
                RENAMED_NEW => Event::RenamedNew(path),
                // Unknown actions: treat the path as changed.
                _ => Event::Modified(path),
            });
            if next == 0 {
                break;
            }
            at += next as usize;
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::time::{Instant, SystemTime};

    use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};

    use super::*;
    use crate::scan::{Bounds, MAX_DEPTH};
    use crate::sys::{self, Fan, FanReport};

    fn mask() -> WatchMask {
        WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MODIFY
            | WatchMask::ATTRIB
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::DONT_FOLLOW
            | WatchMask::ONLYDIR
    }

    /// Folders found while adding watches: those that could not be read,
    /// and those the system's limits left unwatched.
    #[derive(Default)]
    struct Found {
        unread: Vec<String>,
        over: Vec<String>,
    }

    /// Whether a folder got a watch.
    enum Added {
        Yes,
        /// Past the limits of both fanotify and inotify.
        Over,
    }

    /// The keys of `map` that are `path` or below it. Paths sort with their
    /// folder's contents right after them: everything below `a` lies
    /// between `a/` and `a0` (`0` follows `/`).
    fn at_or_below<V>(map: &BTreeMap<String, V>, path: &str) -> Vec<String> {
        let mut out: Vec<String> = map
            .range(format!("{path}/")..format!("{path}0"))
            .map(|(k, _)| k.clone())
            .collect();
        if map.contains_key(path) {
            out.push(path.to_owned());
        }
        out
    }

    /// The watches of one drive: one fanotify mark for the whole file
    /// system, or a fanotify mark per folder where it can have one, and an
    /// inotify watch for the others.
    struct Marks {
        fan: Option<Fan>,
        /// One mark covers the whole file system: the folders' handles are
        /// only kept.
        whole: bool,
        /// Some folder got a fanotify mark of its own.
        folder_marked: bool,
        ino: Inotify,
        /// Known folders by handle, and their handles by path.
        by_handle: HashMap<Vec<u8>, String>,
        by_path: BTreeMap<String, Vec<u8>>,
        /// Folders with an inotify watch, both ways.
        by_wd: HashMap<WatchDescriptor, String>,
        wd_at: BTreeMap<String, WatchDescriptor>,
    }

    impl Marks {
        fn new(way: Option<WatchWay>) -> io::Result<Self> {
            let fan = match way {
                Some(WatchWay::Inotify) => None,
                // Linux before 5.13 for an account other than root:
                // inotify only.
                None => Fan::new().ok(),
                Some(WatchWay::FileSystem | WatchWay::FolderMarks) => Some(Fan::new()?),
            };
            Ok(Self {
                fan,
                whole: false,
                folder_marked: false,
                ino: Inotify::init()?,
                by_handle: HashMap::new(),
                by_path: BTreeMap::new(),
                by_wd: HashMap::new(),
                wd_at: BTreeMap::new(),
            })
        }

        /// One mark for the whole file system of `root`, where allowed:
        /// asked for by `way`, or `way` not set.
        fn cover_whole(&mut self, root: &Path, way: Option<WatchWay>) -> io::Result<()> {
            if let (None | Some(WatchWay::FileSystem), Some(fan)) = (way, &self.fan) {
                match fan.mark_filesystem(root) {
                    Ok(()) => self.whole = true,
                    Err(e) if way.is_some() => return Err(e),
                    // Not root, or a file system that does not allow it:
                    // marks per folder.
                    Err(_) => {}
                }
            }
            Ok(())
        }

        /// The way this drive is followed; the lowest one when several are
        /// used.
        fn way(&self) -> WatchWay {
            if !self.by_wd.is_empty() {
                WatchWay::Inotify
            } else if self.whole {
                WatchWay::FileSystem
            } else if self.folder_marked {
                WatchWay::FolderMarks
            } else {
                WatchWay::Inotify
            }
        }

        fn keep(&mut self, rel: &str, handle: Vec<u8>) {
            self.by_path.insert(rel.to_owned(), handle.clone());
            self.by_handle.insert(handle, rel.to_owned());
        }

        /// Watches the folder `dir` at `rel`: fanotify first, then inotify.
        fn add(&mut self, dir: &Path, rel: &str) -> io::Result<Added> {
            if self.whole {
                match sys::handle_of(dir) {
                    Ok(h) => {
                        self.keep(rel, h);
                        return Ok(Added::Yes);
                    }
                    Err(e) if gone(&e) => return Err(e),
                    // Its reports could not be matched to it: a watch of its
                    // own.
                    Err(_) => {}
                }
            }
            if let Some(fan) = &self.fan {
                match fan.mark_folder(dir) {
                    Ok(()) => match sys::handle_of(dir) {
                        Ok(h) => {
                            self.keep(rel, h);
                            self.folder_marked = true;
                            return Ok(Added::Yes);
                        }
                        // A mark whose reports cannot be matched to the
                        // folder is of no use: taken off again, and inotify
                        // watches the folder instead.
                        Err(_) => {
                            let _ = fan.unmark_folder(dir);
                        }
                    },
                    Err(e) if gone(&e) => return Err(e),
                    // Not allowed to be read. Its handle is kept all the
                    // same: a change of its rights is reported under it.
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        if let Ok(h) = sys::handle_of(dir) {
                            self.keep(rel, h);
                        }
                        return Err(e);
                    }
                    // This Linux does not know the changes asked for
                    // (before 5.17): inotify for every folder, if nothing is
                    // marked yet (closing the group would drop its marks).
                    Err(e)
                        if e.raw_os_error() == Some(libc::EINVAL)
                            && !self.whole
                            && !self.folder_marked =>
                    {
                        self.fan = None;
                    }
                    // Its limit, or a file system it cannot mark.
                    Err(_) => {}
                }
            }
            match self.ino.watches().add(dir, mask()) {
                Ok(wd) => {
                    // A folder watched before under another path (moved)
                    // keeps its watch.
                    if let Some(old) = self.by_wd.insert(wd.clone(), rel.to_owned())
                        && self.wd_at.get(&old) == Some(&wd)
                    {
                        self.wd_at.remove(&old);
                    }
                    self.wd_at.insert(rel.to_owned(), wd);
                    Ok(Added::Yes)
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => Ok(Added::Over),
                Err(e) => Err(e),
            }
        }

        /// The path a fanotify report names: a folder by handle, with a
        /// name in it, or "." for a change of the folder itself (such as
        /// its rights). `None` for a folder not known (outside the drive,
        /// or unwatched), or the top folder itself.
        fn path_of(&self, (handle, name): &(Vec<u8>, std::ffi::OsString)) -> Option<String> {
            let dir = self.by_handle.get(handle)?;
            let name = name.to_str()?;
            let path = match (dir.is_empty(), name) {
                (_, ".") => dir.clone(),
                (true, _) => name.to_owned(),
                (false, _) => format!("{dir}/{name}"),
            };
            (!path.is_empty()).then_some(path)
        }

        /// Forgets the folder at `path`: its handle and its inotify watch's
        /// path. Reports still made under them are dropped.
        fn forget(&mut self, path: &str) {
            if let Some(h) = self.by_path.remove(path)
                && self.by_handle.get(&h).is_some_and(|p| p == path)
            {
                self.by_handle.remove(&h);
            }
            if let Some(wd) = self.wd_at.remove(path)
                && self.by_wd.get(&wd).is_some_and(|p| p == path)
            {
                self.by_wd.remove(&wd);
            }
        }

        /// Forgets `path` and the folders below it (moved away or removed;
        /// those that stay on the drive are watched again at their new
        /// paths, with the same handles and watches).
        fn forget_below(&mut self, path: &str) {
            let mut paths = at_or_below(&self.by_path, path);
            paths.extend(at_or_below(&self.wd_at, path));
            for p in paths {
                self.forget(&p);
            }
        }

        /// Forgets every folder, to be watched again from the top.
        fn clear(&mut self) {
            self.by_handle.clear();
            self.by_path.clear();
            self.by_wd.clear();
            self.wd_at.clear();
            self.folder_marked = false;
        }
    }

    /// What the watch of one drive knows.
    struct State {
        root: PathBuf,
        /// The same rule as the scan's, read once for this watch.
        bounds: Bounds,
        marks: Marks,
        /// Folders that could not be read: watched once they can be.
        unread: BTreeMap<String, ()>,
        /// Folders past the limits: listed afresh every round.
        over: BTreeMap<String, ()>,
        /// inotify: a name moved away, with the report's cookie, until the
        /// report of where it went (the next one, if on the drive).
        moved_from: Option<(u32, String, bool)>,
        stats: Arc<Stats>,
        /// The watch is to end: no further folder is watched.
        stop: Arc<AtomicBool>,
    }

    /// One watch per folder, fanotify where it can, else inotify. Folders
    /// past both limits stay unwatched: every `relist_every` they are
    /// watched if there is room by then, and listed afresh
    /// ([`Event::Relist`]).
    pub(super) fn start(
        root: PathBuf,
        _buffer_bytes: usize,
        tx: Sender<Event>,
        placed: Sender<Result<(), String>>,
        stop: Arc<AtomicBool>,
        config: &Config,
        stats: Arc<Stats>,
    ) -> io::Result<JoinHandle<()>> {
        let mut st = State {
            bounds: Bounds::of(&root),
            marks: Marks::new(config.watch_way)?,
            root,
            unread: BTreeMap::new(),
            over: BTreeMap::new(),
            moved_from: None,
            stats,
            stop,
        };
        st.marks.cover_whole(&st.root, config.watch_way)?;
        let made = made_at(&st.root)?;
        let relist_every = config.relist_every;
        let hook = config.thread_hook.clone();
        thread::Builder::new()
            .name("fs-generic watch".into())
            .spawn(move || {
                let _hooked = hook.as_ref().map(|h| (h.0)());
                // Folders not readable now are counted by the full scan that
                // follows; only those found later are reported. All are kept,
                // so a folder that can be read again is noticed. Folders past
                // the limits are listed by that scan too.
                let watched = st.watch_all().map_err(|e| e.to_string());
                let failed = watched.is_err();
                if placed.send(watched).is_err() || failed {
                    return;
                }
                let mut buf = vec![0u8; 1 << 16];
                let mut next_round = Instant::now() + relist_every;
                let mut next_look = Instant::now() + LOOK_EVERY;
                while !st.stop.load(Ordering::Relaxed) {
                    let mut out = Vec::new();
                    if Instant::now() >= next_look {
                        next_look = Instant::now() + LOOK_EVERY;
                        if is_another(made, made_at(&st.root)) {
                            out.push(Event::Failed("the folder was deleted".into()));
                        }
                    }
                    if Instant::now() >= next_round {
                        next_round = Instant::now() + relist_every;
                        st.relist_round(&mut out);
                    }
                    let mut idle = true;
                    if let Some(fan) = &st.marks.fan {
                        match fan.read(&mut buf) {
                            Ok(reports) => {
                                idle = false;
                                for r in reports {
                                    st.on_fan(r, &mut out);
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(e) => out.push(Event::Failed(e.to_string())),
                        }
                    }
                    match st.marks.ino.read_events(&mut buf) {
                        Ok(events) => {
                            idle = false;
                            let events: Vec<_> = events
                                .map(|ev| (ev.wd, ev.mask, ev.cookie, ev.name.map(OsStr::to_owned)))
                                .collect();
                            for (wd, m, cookie, name) in events {
                                st.on_inotify(&wd, m, cookie, name.as_deref(), &mut out);
                            }
                            // A move away whose other side did not follow
                            // left the drive (or went where it is not
                            // watched).
                            st.moved_off(&mut out);
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => out.push(Event::Failed(e.to_string())),
                    }
                    let failed = out.iter().any(|e| matches!(e, Event::Failed(_)));
                    if !out.into_iter().all(|e| tx.send(e).is_ok()) || failed {
                        break;
                    }
                    if idle {
                        thread::sleep(Duration::from_millis(WAIT_MS as u64));
                    }
                }
            })
    }

    /// How often the top folder is looked at: the marks stay with a deleted
    /// folder and say nothing about one made in its place.
    const LOOK_EVERY: Duration = Duration::from_secs(1);

    /// What tells a folder from another one of its name.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Made {
        /// When it was made: a deleted folder's number is given out again.
        At(SystemTime),
        /// Its number, on exFAT: a rename inside the folder changes the time
        /// it was made there, and the number is kept while it is watched.
        Number(u64),
    }

    /// `None` where the file system does not say.
    fn made_at(folder: &Path) -> io::Result<Option<Made>> {
        let m = fs::metadata(folder)?;
        if sys::is_exfat(folder)? {
            return Ok(Some(Made::Number(m.ino())));
        }
        Ok(m.created().ok().map(Made::At))
    }

    /// Whether the folder that was `was` is gone or another is in its place.
    fn is_another(was: Option<Made>, now: io::Result<Option<Made>>) -> bool {
        match now {
            Ok(now) => was.is_some() && now.is_some() && was != now,
            Err(e) => gone(&e),
        }
    }

    impl State {
        fn count(&self) {
            self.stats
                .unwatched
                .store(self.over.len() as u64, Ordering::Relaxed);
            self.stats.set_watch_way(self.marks.way());
        }

        /// Adds watches for the folder at `rel` and those below it.
        fn add_tree(&mut self, rel: &str, found: &mut Found) -> io::Result<()> {
            let (root, bounds) = (&self.root, &self.bounds);
            add_tree(&mut self.marks, root, rel, bounds, found, &self.stop)
        }

        /// Watches every folder from the top, afresh: at the start, and
        /// after lost reports (watches already there are kept).
        fn watch_all(&mut self) -> io::Result<()> {
            self.marks.clear();
            self.unread.clear();
            self.over.clear();
            self.moved_from = None;
            let mut found = Found::default();
            let done = self.add_tree("", &mut found);
            self.unread
                .extend(found.unread.into_iter().map(|p| (p, ())));
            self.over.extend(found.over.into_iter().map(|p| (p, ())));
            self.count();
            done
        }

        /// Drops `path` and the folders below it from the unreadable and
        /// unwatched ones, and from the watches: it went, moved, or something
        /// new came in its place.
        fn forget_below(&mut self, path: &str) {
            for p in at_or_below(&self.unread, path) {
                self.unread.remove(&p);
            }
            for p in at_or_below(&self.over, path) {
                self.over.remove(&p);
            }
            self.marks.forget_below(path);
        }

        /// Watches the new folder at `path` and those below it; reports
        /// the new ones that could not be read.
        fn watch_new(&mut self, path: &str, out: &mut Vec<Event>) {
            for p in at_or_below(&self.unread, path) {
                self.unread.remove(&p);
            }
            for p in at_or_below(&self.over, path) {
                self.over.remove(&p);
            }
            let mut found = Found::default();
            if let Err(e) = self.add_tree(path, &mut found) {
                out.push(Event::Failed(e.to_string()));
            }
            self.unread
                .extend(found.unread.iter().map(|p| (p.clone(), ())));
            out.extend(found.unread.into_iter().map(Event::Unwatched));
            self.over.extend(found.over.into_iter().map(|p| (p, ())));
            self.count();
        }

        /// A name added at `path`, new or moved here (from where the
        /// [`Event::RenamedOld`] just sent says).
        fn created(&mut self, path: String, is_dir: bool, moved: bool, out: &mut Vec<Event>) {
            out.push(if moved {
                Event::RenamedNew(path.clone())
            } else {
                Event::Added(path.clone())
            });
            // Watched under its new path at once: the reports that follow
            // already use it (a moved folder keeps its watches, whose paths
            // are set again here).
            if is_dir {
                self.watch_new(&path, out);
            }
        }

        /// The rights of the unreadable folder at `path` changed: watched
        /// and listed once it can be read.
        fn rights_changed(&mut self, path: String, out: &mut Vec<Event>) {
            let mut found = Found::default();
            if let Err(e) = self.add_tree(&path, &mut found) {
                out.push(Event::Failed(e.to_string()));
            }
            self.over.extend(found.over.into_iter().map(|p| (p, ())));
            self.count();
            if found.unread.contains(&path) {
                out.push(Event::Modified(path));
            } else {
                self.unread.remove(&path);
                out.push(Event::Readable(path));
                self.unread
                    .extend(found.unread.iter().map(|p| (p.clone(), ())));
                out.extend(found.unread.into_iter().map(Event::Unwatched));
            }
        }

        /// A name gone from `path`: removed, or moved off the drive.
        fn removed(&mut self, path: String, is_dir: bool, out: &mut Vec<Event>) {
            if is_dir {
                self.forget_below(&path);
                self.count();
            }
            out.push(Event::Removed(path));
        }

        /// A name moved from `from` to `to`, both on the drive.
        fn moved(&mut self, from: String, to: String, is_dir: bool, out: &mut Vec<Event>) {
            if is_dir {
                self.forget_below(&from);
            }
            out.push(Event::RenamedOld(from));
            self.created(to, is_dir, true, out);
        }

        /// inotify: the move away waiting for its other side has none.
        fn moved_off(&mut self, out: &mut Vec<Event>) {
            if let Some((_, path, is_dir)) = self.moved_from.take() {
                self.removed(path, is_dir, out);
            }
        }

        /// Reports were lost: the drive is scanned again, and every folder
        /// watched again from the top, as at the start (a lost report may
        /// have moved or added folders).
        fn lost(&mut self, out: &mut Vec<Event>) {
            out.push(Event::Overflow);
            if let Err(e) = self.watch_all() {
                out.push(Event::Failed(e.to_string()));
            }
        }

        /// One round for the folders past the limits: each topmost one is
        /// watched again where there is room, and listed afresh.
        fn relist_round(&mut self, out: &mut Vec<Event>) {
            // Topmost: no folder above it is in the set (one look per
            // level).
            let tops: Vec<String> = self
                .over
                .keys()
                .filter(|p| {
                    !p.match_indices('/')
                        .any(|(i, _)| self.over.contains_key(&p[..i]))
                })
                .cloned()
                .collect();
            for top in tops {
                for p in at_or_below(&self.over, &top) {
                    self.over.remove(&p);
                }
                for p in at_or_below(&self.unread, &top) {
                    self.unread.remove(&p);
                }
                let mut found = Found::default();
                if let Err(e) = self.add_tree(&top, &mut found) {
                    out.push(Event::Failed(e.to_string()));
                }
                self.unread
                    .extend(found.unread.into_iter().map(|p| (p, ())));
                self.over.extend(found.over.into_iter().map(|p| (p, ())));
                out.push(Event::Relist(top));
            }
            self.count();
        }

        fn on_inotify(
            &mut self,
            wd: &WatchDescriptor,
            m: EventMask,
            cookie: u32,
            name: Option<&OsStr>,
            out: &mut Vec<Event>,
        ) {
            let path = self.marks.by_wd.get(wd).and_then(|dir| {
                let name = name.and_then(OsStr::to_str)?;
                Some(if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{dir}/{name}")
                })
            });
            let is_dir = m.contains(EventMask::ISDIR);
            // A move is two reports, one right after the other, with the
            // same cookie: the move away waits for the next report.
            if let Some((c, from, from_dir)) = self.moved_from.take() {
                if m.contains(EventMask::MOVED_TO) && cookie == c {
                    match path {
                        Some(to) => self.moved(from, to, from_dir, out),
                        None => self.removed(from, from_dir, out),
                    }
                    return;
                }
                self.removed(from, from_dir, out);
            }
            if m.contains(EventMask::Q_OVERFLOW) {
                return self.lost(out);
            }
            let Some(path) = path else {
                return;
            };
            if m.contains(EventMask::MOVED_FROM) {
                self.moved_from = Some((cookie, path, is_dir));
            } else if m.contains(EventMask::CREATE) || m.contains(EventMask::MOVED_TO) {
                self.created(path, is_dir, false, out);
            } else if m.contains(EventMask::ATTRIB) && is_dir && self.unread.contains_key(&path) {
                self.rights_changed(path, out);
            } else if m.contains(EventMask::DELETE) {
                self.removed(path, is_dir, out);
            } else {
                out.push(Event::Modified(path));
            }
        }

        fn on_fan(&mut self, r: FanReport, out: &mut Vec<Event>) {
            if r.mask & libc::FAN_Q_OVERFLOW != 0 {
                return self.lost(out);
            }
            let is_dir = r.mask & libc::FAN_ONDIR != 0;
            if r.mask & libc::FAN_RENAME != 0 {
                // One report with both places; either may be outside the
                // drive or unwatched, which makes it a removal or an
                // addition.
                let from = r.at.as_ref().and_then(|a| self.marks.path_of(a));
                let to = r.to.as_ref().and_then(|a| self.marks.path_of(a));
                match (from, to) {
                    (Some(from), Some(to)) => self.moved(from, to, is_dir, out),
                    (Some(from), None) => self.removed(from, is_dir, out),
                    (None, Some(to)) => self.created(to, is_dir, false, out),
                    (None, None) => {}
                }
                return;
            }
            let Some(path) = r.at.as_ref().and_then(|a| self.marks.path_of(a)) else {
                return;
            };
            let (added, gone) = (
                r.mask & libc::FAN_CREATE != 0,
                r.mask & libc::FAN_DELETE != 0,
            );
            if added && gone {
                // Reports of one name combined, in an order not told: what
                // was there goes, and what the disk holds now comes.
                self.removed(path.clone(), true, out);
                if let Ok(m) = fs::symlink_metadata(self.root.join(&path)) {
                    self.created(path, m.is_dir(), false, out);
                }
            } else if added {
                self.created(path, is_dir, false, out);
            } else if r.mask & libc::FAN_ATTRIB != 0 && is_dir && self.unread.contains_key(&path) {
                self.rights_changed(path, out);
            } else if gone {
                self.removed(path, is_dir, out);
            } else {
                out.push(Event::Modified(path));
            }
        }
    }

    /// A folder that is no longer there as a folder: removed ("not
    /// found") or replaced by a file or link ("not a directory").
    fn gone(e: &io::Error) -> bool {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    }

    /// Watches the folder at `rel` below `root` and the folders below it that
    /// [`Bounds`] allows, until `stop` is set. Folders that could not be read
    /// or lie too deep go to `found.unread`, folders past the limits to
    /// `found.over` (relative paths): their changes are not reported. An error
    /// is the top's alone, which must be watched.
    fn add_tree(
        marks: &mut Marks,
        root: &Path,
        rel: &str,
        bounds: &Bounds,
        found: &mut Found,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let mut next = vec![rel.to_owned()];
        while let Some(rel) = next.pop() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let top = rel.is_empty();
            let dir = if top {
                root.to_path_buf()
            } else {
                root.join(&rel)
            };
            if !top && rel.split('/').count() > MAX_DEPTH {
                found.unread.push(rel);
                continue;
            }
            match marks.add(&dir, &rel) {
                Ok(Added::Yes) => {}
                // Past the limits, the folder and those below it are listed,
                // not watched.
                Ok(Added::Over) if !top => found.over.push(rel.clone()),
                Ok(Added::Over) => return Err(io::Error::from_raw_os_error(libc::ENOSPC)),
                Err(e) if top => return Err(e),
                // Gone again already (a short-lived folder), or replaced by a
                // file or link since it was listed ("not a directory", as the
                // watch is asked for folders only and never follows links).
                // The folder above reports the removal and what came in its
                // place ...
                Err(e) if gone(&e) => continue,
                // ... or it may not be watched, is damaged or its path is too
                // long: counted like a folder that could not be read.
                Err(_) => {
                    found.unread.push(rel);
                    continue;
                }
            }
            let read = match fs::read_dir(&dir) {
                Ok(read) => read,
                // Gone or replaced between the watch and the listing: reported
                // by the folder above, as before; not counted as unreadable.
                Err(e) if !top && gone(&e) => continue,
                Err(_) => {
                    found.unread.push(rel);
                    continue;
                }
            };
            for item in read.flatten() {
                let path = item.path();
                // Where something is mounted is not looked at: its server may
                // be gone. Folders only: their type comes with the listing,
                // without a look at each file.
                if !bounds.is_mount(&path)
                    && item.file_type().is_ok_and(|t| t.is_dir())
                    && item.metadata().is_ok_and(|m| bounds.followable(&m, &path))
                    && let Some(name) = item.file_name().to_str()
                {
                    next.push(if top {
                        name.to_owned()
                    } else {
                        format!("{rel}/{name}")
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::imp::parse;
    use super::*;

    fn record(next: u32, action: u32, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut out = Vec::new();
        out.extend_from_slice(&next.to_le_bytes());
        out.extend_from_slice(&action.to_le_bytes());
        out.extend_from_slice(&((units.len() * 2) as u32).to_le_bytes());
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    #[test]
    fn reports_are_read_in_order() {
        let mut buf = record(0, 1, "new folder");
        let len = buf.len() as u32;
        buf[..4].copy_from_slice(&len.to_le_bytes());
        buf.extend(record(0, 4, "a\\old.txt"));
        assert_eq!(
            parse(&buf),
            [
                Event::Added("new folder".into()),
                Event::RenamedOld("a\\old.txt".into())
            ]
        );
    }

    #[test]
    fn damaged_reports_stop_cleanly() {
        let mut buf = record(0, 1, "abc");
        buf.truncate(14);
        assert!(parse(&buf).is_empty());
        // An offset pointing past the end ends the list.
        let mut buf = record(4096, 2, "x");
        assert_eq!(parse(&buf), [Event::Removed("x".into())]);
        buf.clear();
        assert!(parse(&buf).is_empty());
    }
}

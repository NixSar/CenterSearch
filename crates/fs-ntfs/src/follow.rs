//! Windows: keeps one volume of the index matching one NTFS drive from its
//! change journal.
//!
//! On start the place saved with the index (the volume's cursor) is used
//! when the journal still holds every change since; otherwise the drive is
//! read in full, its old entries searchable meanwhile. A drive without a
//! journal gets one. After each batch and each full read the cursor is
//! saved again. After catching up from a saved place the drive is read in
//! full once all the same: Linux changes a drive without writing its
//! journal. Windows' "Safely remove" stops the indexer and closes the
//! drive before the answer goes back.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fs_generic::{DeviceNotice, DriveId, RemovalNotices};
use index_store::ignore::Ignored;
use index_store::{Index, VolumeId, VolumeState};

use crate::cursor::{Cursor, FullBecause, resume};
use crate::indexer::{begin, below, switch_in};
use crate::read::LeftOut;
use crate::record::{FIRST_USER, ROOT};
use crate::source::{self, JournalNow, Opener, Position, Read, Source};
use crate::together::{Common, Together};
use crate::update::{Changes, changes, to_read, way_to};

/// How an [`Indexer`] follows its drive.
#[derive(Debug, Clone)]
pub struct Config {
    /// After the first change of a batch, how long further changes are
    /// collected before the batch goes to the index.
    pub batch_wait: Duration,
    /// Changed records at most per batch.
    pub batch_max: usize,
    /// How often the journal is read when nothing is happening.
    pub poll: Duration,
    /// Folders not indexed, with everything inside them.
    pub excluded: Vec<PathBuf>,
    /// The list of temporary and system files, which are not indexed
    /// either.
    pub ignored: Ignored,
    /// The folder followed, as its names from the drive's top folder; none
    /// for the whole drive.
    pub top: Vec<String>,
    /// The first full read is common to the indexers given the same one.
    pub together: Option<Arc<Together>>,
    /// Opens the drive; without it this program opens it itself.
    pub opener: Option<Arc<dyn Opener>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            batch_wait: Duration::from_millis(100),
            batch_max: 10_000,
            poll: Duration::from_millis(100),
            excluded: Vec::new(),
            ignored: Ignored::default(),
            top: Vec::new(),
            together: None,
            opener: None,
        }
    }
}

/// What an indexer has done, read by the service for the settings page.
#[derive(Debug, Default)]
pub struct Stats {
    /// The index holds the drive as it is: the first full read and the
    /// changes made during it are in, or the changes since the saved place.
    pub ready: AtomicBool,
    /// Full reads done, the first included.
    pub full_reads: AtomicU64,
    /// Length of the last full read, in milliseconds.
    pub last_read_ms: AtomicU64,
    /// Batches of changes applied.
    pub batches: AtomicU64,
    /// File records that could not be read, in the last full read and in
    /// the batches since.
    pub damaged: AtomicU64,
    /// Names the index cannot hold, likewise.
    pub unnamed: AtomicU64,
    /// The drive had no change journal and got one.
    pub journal_made: AtomicBool,
    /// A full read failed while the drive was there.
    pub full_read_failed: AtomicBool,
    /// Why the last full read was needed.
    pub full_because: Mutex<Option<&'static str>>,
    /// Why the indexer stopped by itself, if it did.
    pub failed: Mutex<Option<String>>,
}

impl Stats {
    pub fn failure(&self) -> Option<String> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn full_because(&self) -> Option<&'static str> {
        *self
            .full_because
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn because(why: FullBecause) -> &'static str {
    match why {
        FullBecause::NothingSaved => "nothing saved for the drive",
        FullBecause::OtherDrive => "the place saved is another drive's",
        FullBecause::JournalNew => "the change journal was just switched on",
        FullBecause::JournalChanged => "the change journal was made again",
        FullBecause::PositionGone => "the change journal no longer holds the saved place",
    }
}

/// Why a full read follows a journal that could not be read on.
const UNTRUSTED: &str = "the change journal could not be read on";

/// Why a full read follows catching up from the saved place.
pub const ONCE_MORE: &str = "for changes the change journal does not hold";

/// Why the indexer stops when its folder is no longer where it was.
const MOVED: &str = "the folder was moved, renamed or replaced";

/// The record number of the folder at `names` below the drive's top folder
/// `root`, and it and the folders above it.
fn find_top(dev: &dyn Source, root: &Path, names: &[String]) -> io::Result<(u64, Vec<u64>)> {
    look_up(dev, root, names)?
        .ok_or_else(|| io::Error::other("the folder is reached through a link"))
}

/// [`find_top`]; `None` for a folder reached through a link.
fn look_up(dev: &dyn Source, root: &Path, names: &[String]) -> io::Result<Option<(u64, Vec<u64>)>> {
    if names.is_empty() {
        return Ok(Some((ROOT, Vec::new())));
    }
    let folder = names.iter().fold(root.to_path_buf(), |p, n| p.join(n));
    let top = dev.number(&folder)?;
    let way = way_to(names, top, &mut |n| {
        let mut one = dev.records(&[n])?;
        one.pop().ok_or_else(|| io::ErrorKind::InvalidData.into())
    })?;
    Ok(way.map(|way| (top, way)))
}

/// Which of the `folders` (names from the drive's top folder `root`) can be
/// followed: not those reached through a link. `None`: not there now, or it
/// could not be looked up. The drive is opened with `opener`, or by this
/// program itself.
pub fn followable(
    opener: Option<&Arc<dyn Opener>>,
    root: &Path,
    folders: &[Vec<String>],
) -> io::Result<Vec<Option<bool>>> {
    let dev = source::open(opener, root)?;
    let found = folders.iter().map(|f| look_up(&*dev, root, f));
    Ok(found.map(|f| f.ok().map(|f| f.is_some())).collect())
}

/// Set once the indexer's thread has ended, so nothing of the drive is
/// held any more.
#[derive(Default)]
struct Done {
    ended: Mutex<bool>,
    changed: Condvar,
}

impl Done {
    fn is_set(&self) -> bool {
        *self.ended.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self) {
        *self.ended.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    fn wait(&self, limit: Duration) -> bool {
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let (ended, _) = self
            .changed
            .wait_timeout_while(ended, limit, |e| !*e)
            .unwrap_or_else(PoisonError::into_inner);
        *ended
    }
}

/// Sets [`Done`] when the thread ends, also by a panic.
struct SetWhenDone(Arc<Done>);

impl Drop for SetWhenDone {
    fn drop(&mut self) {
        self.0.set();
    }
}

/// Keeps one volume of the index matching one NTFS drive until stopped or
/// dropped.
pub struct Indexer {
    stop: Arc<AtomicBool>,
    done: Arc<Done>,
    thread: Option<JoinHandle<()>>,
    stats: Arc<Stats>,
    /// Windows' notices about removing the drive; `None` when Windows
    /// gives none for it.
    notices: Option<RemovalNotices>,
}

impl Indexer {
    /// Starts following the drive whose top folder is `root`, or the folder
    /// [`Config::top`] on it, for `volume` (already in the index, top folder
    /// key [`crate::record::ROOT`], or the folder's record number). Fails at once when the drive cannot be opened or read as NTFS, or
    /// has no change journal and none can be switched on.
    pub fn start(
        index: Arc<Index>,
        volume: VolumeId,
        root: PathBuf,
        config: Config,
    ) -> io::Result<Self> {
        Self::start_then(index, volume, root, config, |_| ())
    }

    /// [`Indexer::start`], with `first` called once the drive has opened
    /// and its journal is known, before the volume is read or changed:
    /// the service gives the volume the top folder key there, which it is
    /// given.
    pub fn start_then(
        index: Arc<Index>,
        volume: VolumeId,
        root: PathBuf,
        mut config: Config,
        first: impl FnOnce(u64),
    ) -> io::Result<Self> {
        if index.state(volume).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no such volume in the index",
            ));
        }
        let dev = source::open(config.opener.as_ref(), &root)?;
        let (top, _) = find_top(&*dev, &root, &config.top)?;
        let drive = fs_generic::drive_id(&root)?;
        let (now, made) = dev.journal()?;
        first(top);
        let volumes = index.volumes().into_iter();
        let mut keys = volumes.filter(|v| v.id == volume).map(|v| v.root_key);
        if keys.next() != Some(top) {
            return Err(io::Error::other("the index has another folder's entries"));
        }
        let from = resume(index.cursor(volume).as_deref(), drive, now, made);
        index.set_lookup(volume, true);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Done::default());
        let stats = Arc::new(Stats::default());
        stats.journal_made.store(made, Ordering::Relaxed);
        let notices = {
            let (stop, stats, done) = (stop.clone(), stats.clone(), done.clone());
            RemovalNotices::start(&root, Box::new(move || removal(&stop, &stats, &done))).ok()
        };
        let folder = config.top.iter().fold(root.clone(), |p, n| p.join(n));
        let excluded = config.excluded.iter();
        let left_out = LeftOut {
            folders: excluded.filter_map(|p| below(&folder, p)).collect(),
            ignored: std::mem::take(&mut config.ignored),
        };
        let follow = Follow {
            index,
            volume,
            dev,
            drive,
            root,
            top,
            left_out,
            together: Mutex::new(config.together.take()),
            config,
            stop: stop.clone(),
            stats: stats.clone(),
        };
        let thread = thread::Builder::new().name("fs-ntfs".into()).spawn({
            let done = done.clone();
            move || {
                let _done = SetWhenDone(done);
                // Dropped before `_done`, also by a panic: the drive is
                // closed before a removal is answered.
                let follow = follow;
                if let Err(why) = follow.run(now, from) {
                    let mut failed = follow
                        .stats
                        .failed
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    // A removal's reason stays.
                    failed.get_or_insert(why);
                }
            }
        })?;
        Ok(Self {
            stop,
            done,
            thread: Some(thread),
            stats,
            notices,
        })
    }

    /// Gives the indexer one of Windows' notices about removing its drive,
    /// as Windows does, and returns its answer (`true`: the drive may go).
    /// `None` when the indexer gets no such notices.
    pub fn device_notice(&self, notice: DeviceNotice) -> Option<bool> {
        Some(self.notices.as_ref()?.send(notice))
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Asks the indexer to stop; it does within one journal read.
    pub fn stop_soon(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// `false` once the indexer stopped by itself (see [`Stats::failed`]).
    pub fn is_running(&self) -> bool {
        !self.done.is_set() && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Waits until the index holds the drive as it is; `false` on timeout
    /// or when the indexer stopped first.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.stats.ready.load(Ordering::Acquire) {
                return true;
            }
            if !self.is_running() {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.stats.ready.load(Ordering::Acquire)
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        self.stop_soon();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Windows is removing or locking the drive: the indexer stops, and the
/// answer waits until its thread has ended (at most 10 s), so the drive is
/// closed then. Its entries stay.
fn removal(stop: &AtomicBool, stats: &Stats, done: &Done) {
    *stats.failed.lock().unwrap_or_else(PoisonError::into_inner) =
        Some(fs_generic::REMOVAL.to_owned());
    stop.store(true, Ordering::SeqCst);
    done.wait(Duration::from_secs(10));
}

struct Follow {
    index: Arc<Index>,
    volume: VolumeId,
    dev: Box<dyn Source>,
    drive: DriveId,
    /// The drive's top folder.
    root: PathBuf,
    /// The record number of the folder followed.
    top: u64,
    left_out: LeftOut,
    /// Until the first full read.
    together: Mutex<Option<Arc<Together>>>,
    config: Config,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
}

impl Follow {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Not once stopped: a newer indexer may own the volume.
    fn save(&self, at: Position) {
        let cursor = Cursor {
            drive: self.drive,
            journal: at.journal,
            next: at.next,
        };
        let wanted = || !self.stopped();
        self.index
            .set_cursor_if(self.volume, cursor.to_bytes(), &wanted);
    }

    /// The index holds the drive as it is up to `at`.
    fn caught_up(&self, at: Position) {
        self.index.update_state(self.volume, |s| {
            (s == VolumeState::Updating).then_some(VolumeState::Online)
        });
        self.save(at);
        self.stats.ready.store(true, Ordering::Release);
    }

    /// Where the journal stands. One deleted meanwhile is made again.
    fn position(&self) -> io::Result<Position> {
        let (now, made) = self.dev.journal()?;
        if made {
            self.stats.journal_made.store(true, Ordering::Relaxed);
        }
        Ok(Position {
            journal: now.id,
            next: now.next,
        })
    }

    /// The read shared with other folders, for the first full read of an
    /// indexer started with others.
    fn common_read(&self) -> Option<io::Result<Common>> {
        let mut together = self.together.lock().unwrap_or_else(PoisonError::into_inner);
        let together = together.take()?;
        Some(together.get(&|| self.stopped(), || {
            let at = self.position()?;
            Ok(Common {
                journal: at.journal,
                next: at.next,
                table: self.dev.table(&|| self.stopped())?,
            })
        }))
    }

    /// The folder followed and those above it, looked up again; an error
    /// when another folder is at its path now, or none.
    fn way(&self) -> Result<Vec<u64>, String> {
        match find_top(&*self.dev, &self.root, &self.config.top) {
            Ok((top, way)) if top == self.top => Ok(way),
            _ => Err(MOVED.to_owned()),
        }
    }

    /// Catches up from the saved place (`from`) or reads in full, then
    /// follows the journal until stopped; the reason when it cannot go on.
    /// `now`: the journal as it was at the start, which catching up has to
    /// reach.
    fn run(&self, now: JournalNow, from: Result<i64, FullBecause>) -> Result<(), String> {
        let mut at = Position {
            journal: now.id,
            next: 0,
        };
        let mut full: Option<&'static str> = None;
        let mut once_more = from.is_ok();
        let mut way = self.way()?;
        match from {
            Ok(next) => {
                at.next = next;
                begin(&self.index, self.volume).map_err(|e| e.to_string())?;
            }
            Err(why) => full = Some(because(why)),
        }
        while !self.stopped() {
            if let Some(why) = full.take() {
                once_more = false;
                // The position first: changes during the read are read
                // again after it. A common read has its own.
                let common = self.common_read();
                at = match &common {
                    Some(Ok(read)) => Position {
                        journal: read.journal,
                        next: read.next,
                    },
                    // Told by the full read below.
                    Some(Err(_)) => at,
                    None => self.position().map_err(|e| e.to_string())?,
                };
                *self
                    .stats
                    .full_because
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(why);
                if self.stopped() {
                    // A newer indexer may own the volume.
                    continue;
                }
                if why == ONCE_MORE && matches!(common, Some(Ok(_))) {
                    // The table may be older than the index: its place is
                    // saved before it, so an index saved in between misses
                    // no change at the next start.
                    self.save(at);
                }
                // Moved since it was looked up, no change after the
                // position would say so.
                way = self.way()?;
                if self.full_read(why == ONCE_MORE, common)? {
                    self.save(at);
                }
                continue;
            }
            let mut changed = Vec::new();
            let mut first = None;
            loop {
                match self.dev.changes(at).map_err(|e| e.to_string())? {
                    Read::Untrusted => {
                        full = Some(UNTRUSTED);
                        break;
                    }
                    Read::Changes(more, next) => {
                        at.next = next;
                        if !more.is_empty() && first.is_none() {
                            first = Some(Instant::now());
                        }
                        changed.extend(more);
                    }
                }
                let done = first.is_none_or(|f| {
                    f.elapsed() >= self.config.batch_wait || changed.len() >= self.config.batch_max
                });
                if done || self.stopped() {
                    break;
                }
                thread::sleep(self.config.poll.min(self.config.batch_wait));
            }
            if full.is_some() || self.stopped() {
                continue;
            }
            let ready = self.stats.ready.load(Ordering::Acquire);
            if changed.is_empty() {
                if !ready {
                    // Caught up with the changes since the saved place.
                    self.caught_up(at);
                }
                if std::mem::take(&mut once_more) {
                    full = Some(ONCE_MORE);
                    continue;
                }
                thread::sleep(self.config.poll);
                continue;
            }
            if changed.iter().any(|c| way.contains(&c.file)) {
                way = self.way()?;
            }
            let (numbers, made) = to_read(&self.index, self.volume, self.top, &changed);
            if !numbers.is_empty() && self.apply(&numbers, &made).is_err() {
                // A record that could not be asked for: start over.
                full = Some(UNTRUSTED);
            } else if self.stopped() {
                // A newer indexer may own the volume.
            } else if ready {
                self.save(at);
            } else if at.next >= now.next {
                // Past where the journal stood at the start: on a drive
                // that is never quiet, a read with no changes may not come.
                self.caught_up(at);
                if std::mem::take(&mut once_more) {
                    full = Some(ONCE_MORE);
                }
            }
        }
        Ok(())
    }

    /// Applies the batch for the records `numbers`, then lists what the
    /// folders moved in from an unlisted place hold (those not in `made`).
    fn apply(&self, numbers: &[u64], made: &HashSet<u64>) -> io::Result<()> {
        let c = self.changes(numbers)?;
        if self.stopped() {
            return Ok(());
        }
        let wanted = || !self.stopped();
        self.index.apply_if(self.volume, c.changes, &wanted);
        let s = &self.stats;
        s.batches.fetch_add(1, Ordering::Relaxed);
        s.damaged.fetch_add(c.damaged, Ordering::Relaxed);
        s.unnamed.fetch_add(c.unnamed, Ordering::Relaxed);
        let moved_in: Vec<u64> = c
            .entered
            .into_iter()
            .filter(|f| !made.contains(f))
            .collect();
        if moved_in.is_empty() {
            return Ok(());
        }
        let inside = self.inside(&moved_in)?;
        let c = self.changes(&inside)?;
        if self.stopped() {
            return Ok(());
        }
        self.index.apply_if(self.volume, c.changes, &wanted);
        s.damaged.fetch_add(c.damaged, Ordering::Relaxed);
        s.unnamed.fetch_add(c.unnamed, Ordering::Relaxed);
        Ok(())
    }

    fn changes(&self, numbers: &[u64]) -> io::Result<Changes> {
        // Asked for all at once.
        let mut seen = HashSet::new();
        let mut wanted = numbers.to_vec();
        wanted.retain(|&n| n >= FIRST_USER && n != self.top && seen.insert(n));
        let read = self.dev.records(&wanted)?;
        let mut read: HashMap<_, _> = wanted.iter().copied().zip(read).collect();
        let (index, left_out) = (&self.index, &self.left_out);
        changes(index, self.volume, self.top, left_out, &wanted, &mut |n| {
            read.remove(&n)
                .ok_or_else(|| io::ErrorKind::InvalidData.into())
        })
    }

    /// Every record below the folders `tops`, folders before what they
    /// hold, from Windows' listing of the file table.
    fn inside(&self, tops: &[u64]) -> io::Result<Vec<u64>> {
        // Every file by its folder, without the names.
        let mut by_folder = self.dev.folders(&|| self.stopped())?;
        by_folder.sort_unstable();
        let mut out = Vec::new();
        let mut seen: HashSet<u64> = tops.iter().copied().collect();
        let mut next: Vec<u64> = tops.to_vec();
        let mut i = 0;
        while i < next.len() {
            let folder = next[i];
            let from = by_folder.partition_point(|&(parent, _)| parent < folder);
            let held = by_folder[from..].iter();
            for &(_, c) in held.take_while(|&&(parent, _)| parent == folder) {
                if seen.insert(c) {
                    out.push(c);
                    next.push(c);
                }
            }
            i += 1;
        }
        Ok(out)
    }

    /// `false` when stopped first: then the index is left as it is, since
    /// a newer indexer may own the volume, or the drive is leaving. `quiet`:
    /// the index is up to date with the journal, and stays online meanwhile.
    fn full_read(&self, quiet: bool, common: Option<io::Result<Common>>) -> Result<bool, String> {
        let start = Instant::now();
        let (while_in, before) = if quiet {
            (VolumeState::Online, None)
        } else {
            let before = begin(&self.index, self.volume).map_err(|e| e.to_string())?;
            (VolumeState::Updating, before)
        };
        let read = match common {
            Some(common) => common.map(|r| r.table.below(self.top, &self.left_out)),
            None => {
                let table = self.dev.table(&|| self.stopped());
                table.map(|t| t.below(self.top, &self.left_out))
            }
        };
        if self.stopped() {
            return Ok(false);
        }
        let s = &self.stats;
        if read.is_err() && std::fs::read_dir(&self.root).is_ok() {
            s.full_read_failed.store(true, Ordering::Relaxed);
        }
        let states = (while_in, before);
        let wanted = || !self.stopped();
        let report = switch_in(&self.index, self.volume, states, read, start, &wanted)
            .map_err(|e| e.to_string())?;
        if self.stopped() {
            return Ok(false);
        }
        s.full_reads.fetch_add(1, Ordering::Relaxed);
        s.last_read_ms
            .store(report.took.as_millis() as u64, Ordering::Relaxed);
        s.damaged.store(report.damaged, Ordering::Relaxed);
        s.unnamed.store(report.unnamed, Ordering::Relaxed);
        // Ready once the changes made during the read are in too.
        Ok(true)
    }
}

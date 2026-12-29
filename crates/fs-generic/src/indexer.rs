//! Runs one drive: a full scan, then changes as they are reported.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use index_store::ignore::Ignored;
use index_store::{Index, NewEntry, VolumeId, VolumeState};

use crate::drives::drive_id;
use crate::names::{Names, Place, Reader, Watching};
use crate::scan::{Bounds, LeftOut};
use crate::update::{Outcome, Updater};
use crate::watch::{Event, WatchWay, Watcher};

#[derive(Debug, Clone)]
pub struct Config {
    /// Room for change reports between two reads: 1 MB; network
    /// shares use 64 KB (fs-network).
    pub buffer_bytes: usize,
    /// After the first report of a batch, how long further reports are
    /// collected before the batch goes to the index.
    pub batch_wait: Duration,
    /// Reports at most per batch.
    pub batch_max: usize,
    /// Folders not indexed, with everything inside them.
    pub excluded: Vec<PathBuf>,
    /// The list of temporary and system files, which are not indexed
    /// either.
    pub ignored: Ignored,
    /// (Linux) How often folders past the system's watch limit are listed
    /// again, and watched if there is room by then.
    pub relist_every: Duration,
    /// (Linux) One way of following changes instead of the first that
    /// works.
    pub watch_way: Option<WatchWay>,
    /// Lists the whole drive instead of walking its folders, at every full
    /// scan (fs-ntfs's read of the file table on Linux).
    pub full_read: Option<FullRead>,
    /// Run first on every thread the indexer works on (its scans' threads
    /// and the watcher's), and around [`Indexer::start`] on the calling
    /// thread; what it returns is held until that thread's work ends.
    /// fs-network sets it so the threads act as a share's user on Windows.
    pub thread_hook: Option<ThreadHook>,
    /// Changes are not followed: the whole folder is scanned again this
    /// often instead, the old list searchable meanwhile (network mounts on
    /// Linux, where changes made by other computers are not reported).
    pub rescan_every: Option<Duration>,
    /// The root is on a network mount (Linux), with no disk behind it: it
    /// is known by its device number ([`crate::network_mount_id`]), and a
    /// full scan counts as whole only while this check says the mount is
    /// there (gone, its mount point is an empty local folder).
    pub network_mount: Option<MountCheck>,
    /// Reads the folders and watches them, for a program that may not read
    /// them all; without it this program does both itself.
    pub names: Option<Arc<dyn Names>>,
}

/// Whether a network mount still holds the root (see
/// [`Config::network_mount`]).
pub type CheckFn = dyn Fn(&Path) -> bool + Send + Sync;

/// A check of the root's network mount (see [`Config::network_mount`]).
#[derive(Clone)]
pub struct MountCheck(pub Arc<CheckFn>);

impl std::fmt::Debug for MountCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MountCheck")
    }
}

/// The identity of the drive holding the root, as a full scan sees it:
/// `None` when it cannot be told, or the network mount is gone.
fn root_id(root: &Path, config: &Config) -> Option<crate::drives::DriveId> {
    match &config.network_mount {
        Some(check) => (check.0)(root)
            .then(|| crate::drives::network_mount_id(root).ok())
            .flatten(),
        None => drive_id(root).ok(),
    }
}

/// Called at the start of a thread's work; the value returned is dropped
/// when the work ends (see [`Config::thread_hook`]).
pub type HookFn = dyn Fn() -> Box<dyn std::any::Any> + Send + Sync;

/// A hook for the indexer's threads (see [`Config::thread_hook`]).
#[derive(Clone)]
pub struct ThreadHook(pub Arc<HookFn>);

impl std::fmt::Debug for ThreadHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ThreadHook")
    }
}

thread_local! {
    /// What the hook returned on a scan thread, held for the thread's life.
    static HELD: RefCell<Option<Box<dyn std::any::Any>>> = const { RefCell::new(None) };
}

/// The threads an indexer with a hook scans on: every one runs the hook
/// first. Without a hook, scans use rayon's shared threads.
fn hooked_pool(hook: &ThreadHook) -> io::Result<rayon::ThreadPool> {
    let hook = hook.clone();
    rayon::ThreadPoolBuilder::new()
        .thread_name(|i| format!("fs-generic scan {i}"))
        .start_handler(move |_| HELD.with(|h| *h.borrow_mut() = Some((hook.0)())))
        .exit_handler(|_| HELD.with(|h| drop(h.borrow_mut().take())))
        .build()
        .map_err(io::Error::other)
}

impl Default for Config {
    fn default() -> Self {
        Self {
            buffer_bytes: 1 << 20,
            batch_wait: Duration::from_millis(100),
            batch_max: 10_000,
            excluded: Vec::new(),
            ignored: Ignored::default(),
            relist_every: Duration::from_secs(5 * 60),
            watch_way: None,
            full_read: None,
            thread_hook: None,
            rescan_every: None,
            network_mount: None,
            names: None,
        }
    }
}

/// The entries of the whole drive from its top folder and the excluded
/// folders, keyed under the volume's top folder key. Keys given for later
/// changes start above the highest key in the volume.
pub type ReadAll = dyn Fn(&Path, &[PathBuf]) -> io::Result<Vec<NewEntry>> + Send + Sync;

/// A full read that replaces the folder walk (see [`Config::full_read`]).
#[derive(Clone)]
pub struct FullRead(pub Arc<ReadAll>);

impl std::fmt::Debug for FullRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FullRead")
    }
}

/// What an indexer has done, read by the service for the settings page.
#[derive(Debug, Default)]
pub struct Stats {
    /// Folders that could not be read in the last full scan, plus those
    /// found since in new folders.
    pub skipped: AtomicU64,
    /// Names the index cannot hold, in the last full scan.
    pub unnamed: AtomicU64,
    /// (Linux) Folders the system's watch limit leaves unwatched: listed
    /// again every [`Config::relist_every`] instead.
    pub unwatched: AtomicU64,
    /// Full scans done, the first included.
    pub scans: AtomicU64,
    /// Full scans not used because the drive left or changed while they
    /// ran.
    pub cut_short: AtomicU64,
    /// [`Config::full_read`] failed while the drive was there.
    pub full_read_failed: AtomicBool,
    /// Length of the last full scan, in milliseconds.
    pub last_scan_ms: AtomicU64,
    /// Batches of changes applied.
    pub batches: AtomicU64,
    /// The first full scan is in the index.
    pub ready: AtomicBool,
    /// Why the indexer stopped by itself, if it did.
    pub failed: Mutex<Option<String>>,
    /// The next key to give out. Every full scan starts again from 1, so
    /// while one runs, the keys given out are the entries found so far.
    keys: AtomicU64,
    /// A full scan is running.
    scanning: AtomicBool,
    /// (Linux) How changes are followed: 0 not known, else 1 + the
    /// [`WatchWay`] in its order.
    way: AtomicU8,
}

impl Stats {
    /// Entries the full scan running now has found so far; 0 when no full
    /// scan runs.
    pub fn found(&self) -> u64 {
        if self.scanning.load(Ordering::Relaxed) {
            self.keys.load(Ordering::Relaxed).saturating_sub(1)
        } else {
            0
        }
    }

    /// Keys given out since the last full scan began, one per entry found
    /// (for tests: how far a stopped scan got).
    #[doc(hidden)]
    pub fn keys_given(&self) -> u64 {
        self.keys.load(Ordering::Relaxed).saturating_sub(1)
    }

    /// (Linux) How this drive's changes are followed; the lowest way when
    /// several are used.
    pub fn watch_way(&self) -> Option<WatchWay> {
        match self.way.load(Ordering::Relaxed) {
            1 => Some(WatchWay::FileSystem),
            2 => Some(WatchWay::FolderMarks),
            3 => Some(WatchWay::Inotify),
            _ => None,
        }
    }

    pub(crate) fn set_watch_way(&self, way: WatchWay) {
        let n = match way {
            WatchWay::FileSystem => 1,
            WatchWay::FolderMarks => 2,
            WatchWay::Inotify => 3,
        };
        self.way.store(n, Ordering::Relaxed);
    }

    pub fn failure(&self) -> Option<String> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Keeps one volume of the index matching one drive (or folder) until
/// stopped or dropped.
pub struct Indexer {
    stop: Arc<AtomicBool>,
    /// Set as the thread's last step.
    done: Arc<Done>,
    thread: Option<JoinHandle<()>>,
    stats: Arc<Stats>,
    /// Windows' notices about removing the drive; `None` when Windows
    /// gives none for it.
    #[cfg(windows)]
    notices: Option<crate::sys::RemovalNotices>,
}

/// Why an indexer stopped after a scan the drive did not let it finish.
pub const CUT_SHORT: &str = "the drive could not be read to the end";

/// Why an indexer stopped when Windows removed its drive, asked to, or
/// locked it (a disk check or a format).
pub const REMOVAL: &str = "Windows is removing or locking the drive";

/// Windows' notices about removing a drive (`WM_DEVICECHANGE`).
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceNotice {
    /// Asked whether the drive may be removed ("Safely remove").
    RemovalAsked,
    /// Another program refused the removal: the drive stays.
    RemovalRefused,
    /// The drive is being removed without asking.
    RemovalPending,
    /// The drive is gone.
    Removed,
    /// A program locks the drive for itself (a disk check, a format).
    Locked,
    /// The drive's file system is taken off line.
    Dismounted,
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

    /// `false` if the thread did not end within `limit`.
    #[cfg_attr(not(windows), allow(dead_code))]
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

/// Windows is removing the drive: the indexer stops, and the answer waits
/// until its thread has ended (at most 10 s), so nothing of the drive is
/// held then. Its entries stay; the service marks the drive offline once
/// it is gone, or starts the indexer again if it stays.
#[cfg(windows)]
fn removal(stop: &AtomicBool, stats: &Stats, done: &Done) {
    // The reason first: the service may see the thread ended before the
    // answer goes back.
    *stats.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(REMOVAL.to_owned());
    stop.store(true, Ordering::SeqCst);
    done.wait(Duration::from_secs(10));
}

/// Smallest report buffer used. A buffer of 0 bytes would count every read
/// as lost reports and rescan without end. Any buffer too small for a
/// report does the same for that report (a name of 255 characters needs
/// 522 bytes), so real use keeps the 1 MB default; tests use 64 bytes to
/// lose reports on purpose.
const MIN_BUFFER: usize = 64;

/// How long the loop waits for reports before checking for a stop and
/// settling a lone rename.
const IDLE: Duration = Duration::from_millis(200);

impl Indexer {
    /// The volume must already be in the index. Its entries stay
    /// searchable, marked [`VolumeState::Updating`], until the first scan
    /// replaces them; then it is [`VolumeState::Online`]. Changes are
    /// followed from before the scan starts, so none are missed. A
    /// volume marked offline is not scanned: the indexer stops at once
    /// (see [`Stats::failed`]) and the state is left alone.
    pub fn start(
        index: Arc<Index>,
        volume: VolumeId,
        root: PathBuf,
        config: Config,
    ) -> io::Result<Self> {
        if index.state(volume).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no such volume in the index",
            ));
        }
        // Held until this returns: the drive is opened here.
        let _hooked = config.thread_hook.as_ref().map(|h| (h.0)());
        let pool = config.thread_hook.as_ref().map(hooked_pool).transpose()?;
        let (tx, rx) = mpsc::channel();
        let buffer = config.buffer_bytes.max(MIN_BUFFER);
        let stats = Arc::new(Stats::default());
        // Without a watcher the indexer keeps a sender itself, so the
        // reports stay open; with one, only the watcher holds it, and its
        // end closes them.
        let place = Place {
            root: root.clone(),
            excluded: config.excluded.clone(),
            ignored: !config.ignored.is_empty(),
        };
        let (watcher, spare) = match (config.rescan_every, &config.names) {
            (Some(_), _) => (None, Some(tx)),
            (None, None) => (
                Some(Watcher::start(&root, buffer, tx, &config, stats.clone())?),
                None,
            ),
            (None, Some(names)) => {
                let how = Watching {
                    buffer_bytes: buffer,
                    relist_every: config.relist_every,
                };
                let (names, place) = (names.clone(), place.clone());
                let watcher = Watcher::through(names, place, how, tx, stats.clone())?;
                (Some(watcher), None)
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Done::default());
        #[cfg(windows)]
        let notices = {
            let (stop, stats, done) = (stop.clone(), stats.clone(), done.clone());
            crate::sys::RemovalNotices::start(
                &root,
                Box::new(move || removal(&stop, &stats, &done)),
            )
            .ok()
        };
        let root_key = index
            .volumes()
            .into_iter()
            .find(|v| v.id == volume)
            .map_or(crate::ROOT_KEY, |v| v.root_key);
        let run = Run {
            index,
            volume,
            root_key,
            drive: root_id(&root, &config),
            bounds: RefCell::new(Arc::new(Bounds::of(&root).with_stop(stop.clone()))),
            root,
            reader: Reader {
                place,
                names: config.names.clone(),
                left_out: LeftOut::new(&config.excluded, config.ignored.clone()),
                stop: stop.clone(),
            },
            config,
            stop: stop.clone(),
            stats: stats.clone(),
            scan_unread: RefCell::default(),
            _reports: spare,
        };
        let thread = thread::Builder::new().name("fs-generic".into()).spawn({
            let done = done.clone();
            move || {
                let _done = SetWhenDone(done);
                // With a hook, all the work runs on the hooked threads, and
                // the scans' own threads come from the same pool.
                match pool {
                    Some(pool) => pool.install(move || run.go(watcher, rx)),
                    None => run.go(watcher, rx),
                }
            }
        })?;
        Ok(Self {
            stop,
            done,
            thread: Some(thread),
            stats,
            #[cfg(windows)]
            notices,
        })
    }

    /// Gives the indexer one of Windows' notices about removing its drive,
    /// as Windows does, and returns its answer (`true`: the drive may go).
    /// `None` when the indexer gets no such notices.
    #[cfg(windows)]
    pub fn device_notice(&self, notice: DeviceNotice) -> Option<bool> {
        Some(self.notices.as_ref()?.send(notice))
    }

    /// Whether the handle registered for Windows' notices is still open
    /// (for tests: it keeps the drive from being removed). `None` when the
    /// indexer gets no such notices.
    #[cfg(windows)]
    #[doc(hidden)]
    pub fn notices_hold_drive(&self) -> Option<bool> {
        Some(self.notices.as_ref()?.holds_drive())
    }

    /// Tells the indexer to stop, without waiting for it. From then on it
    /// changes nothing in the index, even if a scan is still running, so
    /// another indexer may start on the same volume at once. Dropping the
    /// indexer waits for its thread.
    pub fn stop_soon(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// `false` once the indexer stopped by itself (see [`Stats::failed`]).
    pub fn is_running(&self) -> bool {
        // Done is set as the thread's last step, after everything of the
        // drive is let go: from then on it counts as ended.
        !self.done.is_set() && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Waits until the first full scan is in the index.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.stats.ready.load(Ordering::Acquire) {
                return true;
            }
            if !self.is_running() {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Run {
    index: Arc<Index>,
    volume: VolumeId,
    root: PathBuf,
    /// The volume's top folder key.
    root_key: u64,
    reader: Reader,
    /// Where scans may go, as read by the last full scan.
    bounds: RefCell<Arc<Bounds>>,
    config: Config,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    /// The folders the last full scan could not list ([`Updater::scan_unread`]).
    scan_unread: RefCell<std::collections::HashSet<String>>,
    /// The drive the indexer started on: a scan of another one (a network
    /// mount gone, its empty mount point left) is not a whole scan.
    drive: Option<crate::drives::DriveId>,
    /// Keeps the reports open while no watcher sends any
    /// ([`Config::rescan_every`]).
    _reports: Option<mpsc::Sender<Event>>,
}

impl Run {
    fn go(self, watcher: Option<Watcher>, rx: Receiver<Event>) {
        // Held in the stats, so the service can show the entries a full
        // scan has found so far.
        let stats = self.stats.clone();
        let keys = &stats.keys;
        keys.store(1, Ordering::Relaxed);
        if let Some(watcher) = &watcher {
            match watcher.wait_placed(&self.stop) {
                Some(Ok(())) => {}
                Some(Err(e)) => return self.failed(e),
                None => return,
            }
        }
        let intact = self.full_scan(keys);
        let mut updater = Updater {
            index: &self.index,
            volume: self.volume,
            root: &self.root,
            root_key: self.root_key,
            keys,
            reader: &self.reader,
            bounds: self.bounds.borrow().clone(),
            renamed_from: None,
            skipped: 0,
            readable: 0,
            scan_unread: &self.scan_unread,
            fresh: false,
            unreadable: false,
        };
        let mut failure = if intact {
            self.after_scan(&mut updater, keys, &rx)
        } else {
            Some(CUT_SHORT.to_owned())
        };
        // With the changes made during the scan.
        self.stats.ready.store(true, Ordering::Release);
        self.count_skipped(&mut updater);
        let mut last_scan = Instant::now();
        while failure.is_none() && !self.stop.load(Ordering::Relaxed) {
            let first = match rx.recv_timeout(IDLE) {
                Ok(e) => e,
                Err(RecvTimeoutError::Timeout)
                    if self
                        .config
                        .rescan_every
                        .is_some_and(|every| last_scan.elapsed() >= every) =>
                {
                    failure = if self.rescan(&mut updater, keys, &rx) {
                        self.after_scan(&mut updater, keys, &rx)
                    } else {
                        Some(CUT_SHORT.to_owned())
                    };
                    last_scan = Instant::now();
                    self.count_skipped(&mut updater);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {
                    let lone = updater.flush();
                    self.apply(lone);
                    self.count_skipped(&mut updater);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    failure = Some("change reports stopped".to_owned());
                    break;
                }
            };
            let mut batch = vec![first];
            let until = Instant::now() + self.config.batch_wait;
            while batch.len() < self.config.batch_max {
                let left = until.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(e) => batch.push(e),
                    Err(_) => break,
                }
            }
            match updater.changes(batch) {
                Outcome::Changes(c) => self.apply(c),
                Outcome::Rescan => {
                    failure = if self.rescan(&mut updater, keys, &rx) {
                        self.after_scan(&mut updater, keys, &rx)
                    } else {
                        Some(CUT_SHORT.to_owned())
                    };
                }
                Outcome::Failed(e) => failure = Some(e),
            }
            self.count_skipped(&mut updater);
        }
        drop(watcher);
        if let Some(e) = failure {
            self.failed(e);
        }
    }

    /// Notes why the indexer stops. A reason set from outside (Windows
    /// removing the drive) stays.
    fn failed(&self, why: String) {
        self.stats
            .failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(why);
    }

    /// Adds the folders the updater could not read to the source's figure.
    fn count_skipped(&self, updater: &mut Updater<'_>) {
        self.stats
            .skipped
            .fetch_add(std::mem::take(&mut updater.skipped), Ordering::Relaxed);
        let readable = std::mem::take(&mut updater.readable);
        let skipped = &self.stats.skipped;
        let mut n = skipped.load(Ordering::Relaxed);
        while let Err(now) = skipped.compare_exchange_weak(
            n,
            n.saturating_sub(readable),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            n = now;
        }
    }

    fn apply(&self, changes: Vec<index_store::Change>) {
        // A newer indexer may own the volume now (see `Indexer::stop_soon`).
        let wanted = || !self.stop.load(Ordering::SeqCst);
        if !changes.is_empty() && wanted() {
            self.index.apply_if(self.volume, changes, &wanted);
            self.stats.batches.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Reports were lost: those still queued describe the old state, and
    /// the fresh scan covers them.
    /// `false` if the scan was cut short.
    fn rescan(&self, updater: &mut Updater<'_>, keys: &AtomicU64, rx: &Receiver<Event>) -> bool {
        while rx.try_recv().is_ok() {}
        updater.renamed_from = None;
        // The fresh scan counts every folder it cannot read anew; counts
        // gathered before it would be counted twice.
        updater.skipped = 0;
        updater.readable = 0;
        keys.store(1, Ordering::Relaxed);
        let intact = self.full_scan(keys);
        updater.bounds = self.bounds.borrow().clone();
        intact
    }

    /// Applies the reports queued while a full scan ran. A folder renamed
    /// then is scanned again under its new name (see [`Updater::fresh`]).
    /// Returns why the indexer must stop, if it must.
    fn after_scan(
        &self,
        updater: &mut Updater<'_>,
        keys: &AtomicU64,
        rx: &Receiver<Event>,
    ) -> Option<String> {
        loop {
            let queued: Vec<Event> = rx.try_iter().collect();
            updater.fresh = true;
            let mut lost = false;
            for chunk in queued.chunks(self.config.batch_max.max(1)) {
                match updater.changes(chunk.to_vec()) {
                    Outcome::Changes(c) => self.apply(c),
                    Outcome::Rescan => {
                        lost = true;
                        break;
                    }
                    Outcome::Failed(e) => return Some(e),
                }
            }
            updater.fresh = false;
            if !lost {
                return None;
            }
            if !self.rescan(updater, keys, rx) {
                return Some(CUT_SHORT.to_owned());
            }
        }
    }

    /// Scans the whole drive and switches the result in at once. Searches
    /// use the old entries until then. A drive that left or changed during
    /// the scan gives a partial list: the entries kept from before stay,
    /// the state is left as it was, and `false` is returned. The indexer
    /// then stops: its reports and keys no longer match the index, and the
    /// service starts a new one while the drive is there.
    fn full_scan(&self, keys: &AtomicU64) -> bool {
        let start = Instant::now();
        if self.stop.load(Ordering::SeqCst) {
            return false;
        }
        let id = root_id(&self.root, &self.config);
        // A volume marked offline (its drive left; the service does that)
        // is not scanned: the state stays as the service set it.
        let mut before = None;
        let allowed = self.index.update_state(self.volume, |s| {
            before = Some(s);
            (!matches!(s, VolumeState::Offline { .. })).then_some(VolumeState::Updating)
        });
        if !allowed {
            self.stats.cut_short.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.stats.scanning.store(true, Ordering::Relaxed);
        // Read again at each full scan, so a mount made since is noticed.
        let bounds = Arc::new(Bounds::of(&self.root).with_stop(self.stop.clone()));
        *self.bounds.borrow_mut() = bounds.clone();
        let (found, read_ok) = match &self.config.full_read {
            None => (
                self.reader.list(&self.root, crate::ROOT_KEY, keys, &bounds),
                true,
            ),
            Some(read) => {
                let entries = (read.0)(&self.root, &self.config.excluded);
                let ok = entries.is_ok();
                let entries = entries.unwrap_or_default();
                // Keys given for later changes start above the read's.
                let top = entries.iter().map(|e| e.key).max().unwrap_or(0);
                keys.store(top.max(self.root_key) + 1, Ordering::Relaxed);
                let found = crate::Scan {
                    entries,
                    ..crate::Scan::default()
                };
                (found, ok)
            }
        };
        self.stats.scanning.store(false, Ordering::Relaxed);
        // A scan that could not tell where it may go was listed one level
        // deep only: not a whole scan.
        let there = id.is_some()
            && (self.drive.is_none() || id == self.drive)
            && bounds.usable()
            && self.reader.readable(&self.root)
            && root_id(&self.root, &self.config) == id;
        let intact = there && read_ok && !found.lost;
        if self.stop.load(Ordering::SeqCst) {
            // Stopped during the scan: a newer indexer may own the volume,
            // or the drive left and the service marked it offline.
            return false;
        }
        // Each change only if nobody (the service marking the drive
        // offline) changed the state meanwhile.
        if self.index.state(self.volume) == Some(VolumeState::Updating) {
            if intact {
                let wanted = || !self.stop.load(Ordering::SeqCst);
                let entries = found.entries;
                if self
                    .index
                    .replace_if(self.volume, entries, &wanted)
                    .is_none()
                {
                    // Stopped meanwhile, or the volume is gone.
                    return false;
                }
                self.index.update_state(self.volume, |s| {
                    (s == VolumeState::Updating).then_some(VolumeState::Online)
                });
            } else if let Some(state) = before {
                self.index.update_state(self.volume, |s| {
                    (s == VolumeState::Updating).then_some(state)
                });
            }
        }
        if !intact {
            self.stats.cut_short.fetch_add(1, Ordering::Relaxed);
            if there && !read_ok {
                self.stats.full_read_failed.store(true, Ordering::Relaxed);
            }
            return false;
        }
        self.stats.skipped.store(found.skipped, Ordering::Relaxed);
        *self.scan_unread.borrow_mut() = found
            .unread
            .iter()
            .filter_map(|p| p.strip_prefix(&self.root).ok())
            .map(|p| crate::update::norm(&p.to_string_lossy()))
            .collect();
        self.stats.unnamed.store(found.unnamed, Ordering::Relaxed);
        self.stats.scans.fetch_add(1, Ordering::Relaxed);
        self.stats
            .last_scan_ms
            .store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
        true
    }
}

/// Marks a volume as offline now, for a drive that left.
pub fn mark_offline(index: &Index, volume: VolumeId) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    index.set_state(volume, VolumeState::Offline { last_seen: now });
}

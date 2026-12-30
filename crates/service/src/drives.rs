//! What is indexed, and when.
//!
//! Only sources are indexed: the drives and folders the user chose, by hand
//! or through the fixed-drive switches (see `settings.rs`). The service
//! still looks at which drives are there, but only to start a source's
//! indexer when its drive is there and to stop it when the drive leaves.
//! Also here: forgetting unplugged sources, and saving the index.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use core_protocol::message::Notice;
use fs_generic::{DriveEvent, DriveId, DriveInfo, DriveMonitor, DriveSource, Indexer, ROOT_KEY};
use fs_network::Overlap;
use index_store::ignore::Ignored;
use index_store::{Index, VolumeId, VolumeInfo, VolumeState};

use crate::images::Place;
use crate::settings::{Settings, Source};
use crate::{Known, Shared, now};

const DAY: i64 = 86_400;

pub(crate) const NOT_CONNECTED: &str = "That drive is not connected. Connect it, then try again.";
pub(crate) const UNKNOWN: &str = "That location is no longer indexed.";

/// Which reader a source gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// fs-ntfs: the file table, then the change journal (Windows) or
    /// fs-generic following the changes (Linux).
    Ntfs,
    /// fs-generic: the folder scan.
    Generic,
}

/// Whole NTFS drives get the NTFS reader; folder sources and other file
/// systems the folder scan (a large folder goes over to the NTFS reader
/// once its size is known, see [`fit_readers`]). NTFS as Windows names it,
/// and as Linux names its drivers (`ntfs3`, the older `ntfs`, and `fuseblk` for ntfs-3g;
/// fs-ntfs checks the drive itself before it is used).
fn pick(file_system: &str, whole: bool) -> Reader {
    if whole && matches!(file_system, "NTFS" | "ntfs3" | "ntfs" | "fuseblk") {
        Reader::Ntfs
    } else {
        Reader::Generic
    }
}

/// A folder on an NTFS drive gets the NTFS reader from this many files and
/// folders on: a smaller one is scanned in a moment.
const LARGE: u64 = 10_000;
/// And only if it holds at least one in this many of the drive's file
/// records, all of which the NTFS reader reads.
const SHARE: u64 = 20;

/// The reader for a folder with `entries` files and folders on an NTFS drive
/// with `records` file records. One that has the NTFS reader keeps it down
/// to half of either limit, so a folder at a limit does not go to and fro.
fn reader_for_size(entries: u64, records: u64, now: Reader) -> Reader {
    let slack = if now == Reader::Ntfs { 2 } else { 1 };
    let entries = entries.saturating_mul(slack);
    if entries >= LARGE && entries.saturating_mul(SHARE) >= records {
        Reader::Ntfs
    } else {
        Reader::Generic
    }
}

/// The indexer running for a source.
pub(crate) enum Running {
    /// fs-generic: the folder scan, or on Linux fs-ntfs's full read with
    /// fs-generic following the changes.
    Generic(Indexer),
    /// fs-ntfs with the change journal.
    #[cfg(windows)]
    Ntfs(fs_ntfs::Indexer),
}

impl Running {
    fn reader(&self) -> Reader {
        match self {
            Running::Generic(_) => Reader::Generic,
            #[cfg(windows)]
            Running::Ntfs(_) => Reader::Ntfs,
        }
    }

    fn is_running(&self) -> bool {
        match self {
            Running::Generic(ix) => ix.is_running(),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.is_running(),
        }
    }

    fn stop_soon(&self) {
        match self {
            Running::Generic(ix) => ix.stop_soon(),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stop_soon(),
        }
    }

    fn failure(&self) -> Option<String> {
        match self {
            Running::Generic(ix) => ix.stats().failure(),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stats().failure(),
        }
    }

    /// The index holds the drive as it is (the first full scan or read is
    /// in, or the changes since the saved place).
    fn ready(&self) -> bool {
        match self {
            Running::Generic(ix) => ix.stats().ready.load(Ordering::Acquire),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stats().ready.load(Ordering::Acquire),
        }
    }

    /// The NTFS file table could not be read, with the drive there.
    fn table_failed(&self) -> bool {
        match self {
            Running::Generic(ix) => ix.stats().full_read_failed.load(Ordering::Relaxed),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stats().full_read_failed.load(Ordering::Relaxed),
        }
    }

    /// For the log once the reader is ready: how changes are followed
    /// (Linux); for the NTFS reader, whether it read the drive in full and
    /// why, or read on from the saved place.
    fn how_ready(&self) -> Option<String> {
        match self {
            Running::Generic(ix) => ix.stats().watch_way().map(|way| {
                let way = match way {
                    fs_generic::WatchWay::FileSystem => {
                        "one fanotify mark for the whole file system"
                    }
                    fs_generic::WatchWay::FolderMarks => "a fanotify mark per folder",
                    fs_generic::WatchWay::Inotify => "an inotify watch per folder",
                };
                let over = match self.unwatched() {
                    0 => String::new(),
                    n => format!(
                        "; {n} folders past the system's watch limits are listed again every 5 \
                         minutes"
                    ),
                };
                format!("changes followed by {way}{over}")
            }),
            #[cfg(windows)]
            Running::Ntfs(ix) => Some(match ix.stats().full_because() {
                Some(why)
                    if why != fs_ntfs::ONCE_MORE
                        && ix.stats().full_reads.load(Ordering::Relaxed) > 0 =>
                {
                    format!("read in full ({why})")
                }
                _ => "read on from the saved place".into(),
            }),
        }
    }

    /// Full scans or full reads done, the first included.
    fn scans(&self) -> u64 {
        match self {
            Running::Generic(ix) => ix.stats().scans.load(Ordering::Relaxed),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stats().full_reads.load(Ordering::Relaxed),
        }
    }

    fn batches(&self) -> u64 {
        match self {
            Running::Generic(ix) => ix.stats().batches.load(Ordering::Relaxed),
            #[cfg(windows)]
            Running::Ntfs(ix) => ix.stats().batches.load(Ordering::Relaxed),
        }
    }

    /// Folders that could not be read; the NTFS reader reads no folders.
    fn skipped(&self) -> u64 {
        match self {
            Running::Generic(ix) => ix.stats().skipped.load(Ordering::Relaxed),
            #[cfg(windows)]
            Running::Ntfs(_) => 0,
        }
    }

    /// Folders past the system's watch limits (Linux).
    fn unwatched(&self) -> u64 {
        match self {
            Running::Generic(ix) => ix.stats().unwatched.load(Ordering::Relaxed),
            #[cfg(windows)]
            Running::Ntfs(_) => 0,
        }
    }

    /// Entries the running full scan has found so far.
    fn found(&self) -> u64 {
        match self {
            Running::Generic(ix) => ix.stats().found(),
            #[cfg(windows)]
            Running::Ntfs(_) => 0,
        }
    }
}

/// A source whose drive is there now.
pub(crate) struct Present {
    /// The drive, with `root` set to the source's own top folder: the
    /// drive's top folder, or the folder.
    pub info: DriveInfo,
    /// The source is the whole drive, not a folder on it.
    whole: bool,
    pub indexer: Option<Running>,
    /// The other reader, filling a hidden volume that takes this one's place
    /// once it is ready.
    next: Option<(VolumeId, Running)>,
    /// The running indexer's readiness is in the log.
    told_ready: bool,
    /// The NTFS reader could not be used: the source is scanned folder by
    /// folder instead, until it is connected or scanned again.
    by_folders: bool,
    /// Stops of the indexer in a row without a full scan between.
    failures: u32,
    /// When to start an indexer again after one stopped.
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Drives {
    /// Sources whose drive is there, by their volume.
    pub present: BTreeMap<VolumeId, Present>,
    pub known: Known,
    /// The day (days since 1970) each forget notice was last sent.
    noticed: HashMap<VolumeId, i64>,
    /// Indexers started for each source since the service started.
    started: HashMap<VolumeId, u64>,
    /// The drives there at the last look, sources or not.
    pub seen: Vec<DriveInfo>,
    /// The network sources reached at the last look (`network.rs`).
    pub network: crate::network::Reached,
    /// The drives have been looked at once; before that `seen` is empty.
    polled: bool,
    /// "Index all hard drives and SSDs" was turned on before the first look: the fixed
    /// drives that look finds are added then.
    fixed_at_first_look: bool,
    /// The settings could not be saved when a source was to take the place
    /// of others: tried again then.
    replace_after: Option<Instant>,
    /// The folders on each NTFS drive as they were last judged, by the
    /// drive's key.
    judged: HashMap<String, Judged>,
    /// The common read of the folders started on a drive, while one of them
    /// waits for it.
    together: HashMap<String, Weak<fs_ntfs::Together>>,
}

/// Stops an indexer without waiting: dropping one waits for its thread,
/// which may be in a scan of several minutes. It changes nothing in the
/// index from the moment this returns, so a new one may start at once.
fn let_go(ix: Running) {
    ix.stop_soon();
    let _ = thread::Builder::new()
        .name("indexer-stop".into())
        .spawn(move || drop(ix));
}

/// Ends the change to the other reader, if one is under way.
fn drop_next(index: &Index, p: &mut Present) {
    if let Some((v, ix)) = p.next.take() {
        let_go(ix);
        index.remove_volume(v);
    }
}

impl Drives {
    pub fn stop_all(&mut self) {
        for (v, p) in std::mem::take(&mut self.present) {
            self.remember(v, &p);
            if let Some((_, ix)) = p.next {
                let_go(ix);
            }
            if let Some(ix) = p.indexer {
                let_go(ix);
            }
        }
    }

    fn remember(&mut self, v: VolumeId, p: &Present) {
        let skipped = p.indexer.as_ref().map_or(0, Running::skipped);
        self.known.insert(v, (p.info.file_system.clone(), skipped));
    }

    /// File system, skipped folders and unwatched folders, for the status.
    /// A drive not there has no unwatched folders.
    pub fn details(&self, v: VolumeId) -> (String, u64, u64) {
        if let Some(p) = self.present.get(&v) {
            let ix = p.indexer.as_ref();
            return (
                p.info.file_system.clone(),
                ix.map_or(0, Running::skipped),
                ix.map_or(0, Running::unwatched),
            );
        }
        let (kind, skipped) = self.known.get(&v).cloned().unwrap_or_default();
        (kind, skipped, 0)
    }

    /// Entries the source's running scan has found so far; 0 when none
    /// runs.
    pub fn found(&self, v: VolumeId) -> u64 {
        self.present
            .get(&v)
            .and_then(|p| p.indexer.as_ref())
            .map_or(0, Running::found)
    }

    /// For tests: per source there now, the full scans or full reads its
    /// running indexer has done, and the indexers started for it since the
    /// service started.
    pub fn scan_counts(&self) -> BTreeMap<u32, (u64, u64)> {
        self.present
            .iter()
            .map(|(v, p)| {
                let scans = p.indexer.as_ref().map_or(0, Running::scans);
                (v.0, (scans, self.started.get(v).copied().unwrap_or(0)))
            })
            .collect()
    }

    /// A count that changes whenever an indexer changed the index.
    fn activity(&self) -> u64 {
        self.present
            .values()
            .filter_map(|p| p.indexer.as_ref())
            .map(|ix| ix.scans() + ix.batches())
            .sum()
    }
}

/// A drive's key in the settings, `<serial>-<size>`.
pub(crate) fn key_of(id: DriveId) -> String {
    format!("{}-{}", id.serial, id.size)
}

/// The drives thread: runs until the service stops.
pub(crate) fn run<S: DriveSource>(shared: Arc<Shared>, mut monitor: DriveMonitor<S>) {
    let t = shared.timing.clone();
    let mut last_house: Option<Instant> = None;
    let mut last_save = Instant::now();
    let mut saved = (u64::MAX, u64::MAX);
    while !shared.stopping.load(Ordering::SeqCst) {
        let round = Instant::now();
        let events = monitor.poll();
        let first_fixed = {
            let mut d = shared.drives();
            d.seen = monitor.known().to_vec();
            let first = !d.polled;
            d.polled = true;
            first && std::mem::take(&mut d.fixed_at_first_look)
        };
        if first_fixed {
            add_fixed_at_first_look(&shared);
        }
        if events
            .iter()
            .any(|e| matches!(e, DriveEvent::Arrived(d) if !d.removable))
        {
            new_fixed_drives(&shared);
        }
        reconcile(&shared);
        look_after_indexers(&shared);
        if cfg!(windows) {
            finish_changing_readers(&shared);
            fit_readers(&shared);
        }
        settle_replacing(&shared);
        if last_house.is_none_or(|h| h.elapsed() >= t.housekeeping) {
            housekeeping(&shared);
            last_house = Some(Instant::now());
        }
        if last_save.elapsed() >= t.save_every {
            let now_state = (
                shared.changes.load(Ordering::Relaxed),
                shared.drives().activity(),
            );
            if now_state != saved {
                shared.save_index();
                saved = now_state;
            }
            last_save = Instant::now();
        }
        while round.elapsed() < t.poll && !shared.stopping.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20).min(t.poll));
        }
    }
}

/// Fixed drives the service has never seen: remembered, and made sources
/// when "Also index hard drives and SSDs I connect later" is on.
fn new_fixed_drives(shared: &Shared) {
    let drives = shared.drives();
    let mut s = shared.settings();
    if !s.is_writable() {
        return;
    }
    let mut changed = false;
    for d in drives.seen.iter().filter(|d| !d.removable) {
        let key = key_of(d.id);
        if s.settings.known_fixed.contains(&key) {
            continue;
        }
        s.settings.known_fixed.push(key);
        changed = true;
        if s.settings.add_new_fixed_drives {
            let root = root_text(d);
            shared.log.info(
                match add_source(&shared.index, &mut s.settings, d, None, true) {
                    Ok(_) => format!("{root}: new fixed drive added"),
                    Err(why) => format!("{root}: new fixed drive not added: {why}"),
                },
            );
        }
    }
    if changed && let Err(e) = s.save() {
        shared.log.error(format!("settings not saved: {e}"));
    }
}

/// Compares the sources whose drive is there with the indexers running,
/// and starts and stops them to match.
pub(crate) fn reconcile(shared: &Shared) {
    // Asked before the locks are taken: a drive may answer slowly.
    let folders: BTreeMap<PathBuf, bool> = folder_places(shared)
        .into_iter()
        .map(|p| {
            let there = shared.is_folder(&p);
            (p, there)
        })
        .collect();
    let mut drives = shared.drives();
    let mut wanted: Vec<(VolumeId, DriveInfo, bool)> = Vec::new();
    {
        let mut s = shared.settings();
        let mut moves: Vec<(String, String)> = Vec::new();
        let mut moved = false;
        for src in s.settings.sources.iter_mut() {
            if src.is_network() {
                if let Some(d) = drives.network.get(&VolumeId(src.volume)) {
                    wanted.push((VolumeId(src.volume), d.clone(), false));
                }
                continue;
            }
            // A folder source whose folder is not there (yet) waits.
            let Some((d, root)) = place_of(src, &drives.seen, |p| folders.get(p) == Some(&true))
            else {
                continue;
            };
            let place = root.display().to_string();
            if src.place != place {
                if !src.place.is_empty() {
                    moves.push((src.place.clone(), place.clone()));
                }
                src.place = place;
                moved = true;
            }
            wanted.push((
                VolumeId(src.volume),
                DriveInfo { root, ..d.clone() },
                !src.is_folder(),
            ));
        }
        if !moves.is_empty() {
            shared.images.place_changed(Place::Moved(moves));
        }
        if moved && s.is_writable() && s.save().is_err() {
            shared.log.warn("settings not saved after a source moved");
        }
    }
    let gone: Vec<VolumeId> = drives
        .present
        .iter()
        .filter(|(v, p)| {
            !wanted
                .iter()
                .any(|(w, info, whole)| w == *v && *info == p.info && *whole == p.whole)
        })
        .map(|(v, _)| *v)
        .collect();
    for v in gone {
        left(shared, &mut drives, v);
    }
    for (v, info, whole) in wanted {
        if !drives.present.contains_key(&v) {
            arrived(shared, &mut drives, v, info, whole);
        }
    }
}

/// Where the folder sources may be: on every mount of their drive.
fn folder_places(shared: &Shared) -> Vec<PathBuf> {
    let drives = shared.drives();
    let s = shared.settings();
    let folders = s.settings.sources.iter();
    folders
        .filter(|x| x.is_folder() && !x.is_network())
        .flat_map(|x| {
            let mounts = drives.seen.iter().filter(|d| key_of(d.id) == x.drive);
            mounts.map(|d| d.root.join(&x.below))
        })
        .collect()
}

/// The drive a source is on and the source's top folder now, `there` saying
/// which folders exist. A drive can be mounted at several places (Linux):
/// the one the source was chosen at comes first.
fn place_of<'a>(
    src: &Source,
    seen: &'a [DriveInfo],
    there: impl Fn(&Path) -> bool,
) -> Option<(&'a DriveInfo, PathBuf)> {
    let mounts = seen.iter().filter(|d| key_of(d.id) == src.drive);
    let mut found: Vec<_> = mounts
        .map(|d| {
            let below = src.is_folder().then(|| d.root.join(&src.below));
            (d, below.unwrap_or_else(|| d.root.clone()))
        })
        .collect();
    let chosen = found
        .iter()
        .position(|(_, root)| root.as_path() == Path::new(&src.place));
    if let Some(i) = chosen {
        let (d, root) = found.swap_remove(i);
        return (!src.is_folder() || there(&root)).then_some((d, root));
    }
    found
        .into_iter()
        .find(|(_, root)| !src.is_folder() || there(root))
}

fn root_text(info: &DriveInfo) -> String {
    info.root.display().to_string()
}

/// A source's path, for the log.
pub(crate) fn path_of(shared: &Shared, v: VolumeId) -> String {
    let mut volumes = shared.index.volumes().into_iter();
    volumes
        .find(|x| x.id == v)
        .map_or_else(|| format!("source {}", v.0), |x| x.root)
}

fn left(shared: &Shared, drives: &mut Drives, v: VolumeId) {
    let Some(mut p) = drives.present.remove(&v) else {
        return;
    };
    drives.remember(v, &p);
    drop_next(&shared.index, &mut p);
    if let Some(ix) = p.indexer {
        let_go(ix);
    }
    if shared.index.state(v).is_some() {
        fs_generic::mark_offline(&shared.index, v);
    }
    shared.changed();
    let root = root_text(&p.info);
    shared.log.info(format!("{root}: not there any more"));
}

fn arrived(shared: &Shared, drives: &mut Drives, v: VolumeId, d: DriveInfo, whole: bool) {
    let index = &shared.index;
    let cursor = d.id.to_cursor();
    let root = root_text(&d);
    match index.volumes().into_iter().find(|x| x.id == v) {
        Some(x) if x.root == root => {}
        Some(x) => {
            // Back under another letter or mount point: the volume is made
            // again with the new place, and the scan fills it.
            let state = index.state(v);
            index.remove_volume(v);
            if !add(shared, v, &root, &cursor) {
                return;
            }
            if let Some(s) = state {
                index.set_state(v, s);
            }
            shared
                .log
                .info(format!("{root}: there again, before at {}", x.root));
        }
        None => {
            if !add(shared, v, &root, &cursor) {
                return;
            }
            shared
                .log
                .info(format!("{root}: source there ({})", d.file_system));
        }
    }
    shared.changed();
    // Its indexer is started by `look_after_indexers`, outside the lock.
    drives.present.insert(
        v,
        Present {
            info: d,
            whole,
            indexer: None,
            next: None,
            told_ready: false,
            by_folders: false,
            failures: 0,
            retry_at: Some(Instant::now()),
        },
    );
    drives.noticed.remove(&v);
}

fn add_as(index: &Index, info: VolumeInfo, hidden: bool) -> Result<(), VolumeInfo> {
    if hidden {
        index.add_hidden_volume(info)
    } else {
        index.add_volume(info)
    }
}

fn add(shared: &Shared, id: VolumeId, root: &str, cursor: &[u8]) -> bool {
    let info = VolumeInfo {
        id,
        root: root.to_owned(),
        separator: MAIN_SEPARATOR,
        label: root.to_owned(),
        root_key: ROOT_KEY,
    };
    // Out of sight while it is to take the place of others.
    let hidden = {
        let s = shared.settings();
        let mut sources = s.settings.sources.iter();
        sources.any(|x| x.volume == id.0 && !x.replaces.is_empty())
    };
    if add_as(&shared.index, info, hidden).is_err() {
        shared
            .log
            .error(format!("{root}: source could not be added"));
        return false;
    }
    shared.index.set_cursor(id, cursor.to_vec());
    true
}

/// A path as compared: one entry per part, upper and lower case aside on
/// Windows, where file names ignore case.
fn parts(p: &Path) -> Vec<String> {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                s.to_lowercase()
            } else {
                s.into_owned()
            }
        })
        .collect()
}

/// `path` below `top`, or `None` when it is not inside it. Equal paths
/// give an empty path.
pub(crate) fn below_of(path: &Path, top: &Path) -> Option<PathBuf> {
    let (a, b) = (parts(path), parts(top));
    (a.len() >= b.len() && a[..b.len()] == b[..]).then(|| path.components().skip(b.len()).collect())
}

/// `a` is `b` or inside it.
pub(crate) fn within(a: &str, b: &str) -> bool {
    below_of(Path::new(a), Path::new(b)).is_some()
}

/// The top folder of the drive the system is on.
fn system_drive() -> &'static Path {
    static TOP: OnceLock<PathBuf> = OnceLock::new();
    #[cfg(windows)]
    let top = || {
        let folder = crate::sys::system_folder().unwrap_or_default();
        let top = folder.ancestors().last().filter(|p| p.has_root());
        top.map_or_else(|| PathBuf::from(r"C:\"), Path::to_path_buf)
    };
    #[cfg(not(windows))]
    let top = || PathBuf::from("/");
    TOP.get_or_init(top)
}

/// The ignore list `source` is read with, its top folder being `root`: only
/// a whole drive has one, until it is turned off.
fn ignored_in(source: &Source, root: &Path) -> Ignored {
    if source.is_folder() || source.index_all {
        return Ignored::default();
    }
    Ignored::new(root, system_drive())
}

/// Whether the ignore list of `source` is on; `None` for a folder, and for
/// a drive that no place on the list can be on.
pub(crate) fn ignore_list(source: &Source) -> Option<bool> {
    let none =
        source.is_folder() || Ignored::new(Path::new(&source.place), system_drive()).is_empty();
    (!none).then_some(!source.index_all)
}

/// What a source's reader leaves out.
#[derive(Debug, Clone, Default)]
struct LeftOut {
    folders: Vec<PathBuf>,
    ignored: Ignored,
}

/// What the source `v` with the top folder `root` leaves out: folders the
/// user excluded, those inside it that are sources of their own, and what
/// is on its ignore list.
fn left_out(settings: &Settings, v: VolumeId, root: &Path) -> LeftOut {
    let mut out = LeftOut::default();
    if let Some(source) = settings.sources.iter().find(|x| x.volume == v.0) {
        out.folders = excluded_in(settings, source, root);
        out.folders.extend(own_sources_in(settings, source, root));
        out.ignored = ignored_in(source, root);
    }
    out
}

/// [`left_out`], and the files opened from paired machines: they are never
/// indexed.
fn left_out_of(shared: &Shared, settings: &Settings, v: VolumeId, root: &Path) -> LeftOut {
    let mut out = left_out(settings, v, root);
    out.folders.extend(opened_in(&shared.folders.data, root));
    out
}

/// The folder of the files opened from paired machines, when it is inside
/// `root`.
fn opened_in(data: &Path, root: &Path) -> Option<PathBuf> {
    below_of(&crate::copies::opened_folder(data), root).map(|below| root.join(below))
}

/// The folders inside `source`, whose top folder is `root`, that stay
/// sources of their own.
fn own_sources_in(settings: &Settings, source: &Source, root: &Path) -> Vec<PathBuf> {
    let others = settings.sources.iter().filter(|o| {
        o.volume != source.volume && o.is_folder() && !source.replaces.contains(&o.volume)
    });
    let inside = others.filter_map(|o| below_source(source, root, o, ""));
    inside.map(|below| root.join(below)).collect()
}

/// The excluded folders inside `source`, whose top folder is `root`: its
/// own, and those of a source around it.
fn excluded_in(settings: &Settings, source: &Source, root: &Path) -> Vec<PathBuf> {
    let own = source.excluded.iter().map(|folder| root.join(folder));
    // A source inside this one is no part of it, or has given it its own.
    let around =
        |o: &&Source| o.volume != source.volume && below_source(source, root, o, "").is_none();
    let others = settings.sources.iter().filter(around);
    let others = others.flat_map(|o| o.excluded.iter().map(move |folder| (o, folder)));
    let inside = others.filter_map(|(o, folder)| below_source(source, root, o, folder));
    own.chain(inside.map(|below| root.join(below))).collect()
}

/// Where the folder `inner` of the source `other` lies below the top folder
/// `root` of `source`; `None` when it does not.
fn below_source(source: &Source, root: &Path, other: &Source, inner: &str) -> Option<PathBuf> {
    // A network folder has a key of its own, not one of its drive.
    let network = source.is_network();
    if other.is_network() != network || (!network && other.drive != source.drive) {
        return None;
    }
    let below = if cfg!(windows) && !network {
        below_of(
            &Path::new(&other.below).join(inner),
            Path::new(&source.below),
        )
    } else {
        // One drive may be mounted at several places.
        below_of(&Path::new(&other.place).join(inner), root)
    };
    below.filter(|below| !below.as_os_str().is_empty())
}

/// Folders below a source's top folder without those inside another.
fn outermost(folders: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for folder in folders {
        if !kept.iter().any(|k| within(&folder, k)) {
            kept.retain(|k| !within(k, &folder));
            kept.push(folder);
        }
    }
    kept
}

/// Excludes `folders` of the source `from` from `source`, where they lie in
/// it.
fn exclude(source: &mut Source, from: &Source, folders: &[String]) {
    let root = PathBuf::from(&source.place);
    let below = folders
        .iter()
        .filter_map(|folder| below_source(source, &root, from, folder));
    let below: Vec<String> = below.map(|b| b.display().to_string()).collect();
    source.excluded.extend(below);
    source.excluded = outermost(std::mem::take(&mut source.excluded));
}

/// A source inside `gone`, which is removed, keeps what `gone` excluded in
/// it.
fn keep_exclusions(source: &mut Source, gone: &Source) {
    if below_source(gone, Path::new(&gone.place), source, "").is_some() {
        exclude(source, gone, &gone.excluded);
    }
}

/// Gives `new` the excluded folders of the sources it takes the place of,
/// and the plugins that all of them are excluded from.
fn take_exclusions(new: &mut Source, replaced: &[&Source]) {
    for old in replaced {
        exclude(new, old, &old.excluded);
    }
    if let Some((first, others)) = replaced.split_first() {
        let all = |p: &&String| others.iter().all(|o| o.without_plugins.contains(p));
        new.without_plugins = first.without_plugins.iter().filter(all).cloned().collect();
    }
}

/// Refuses to add the folder at `place` when `source`, whose top folder is
/// `root`, has it or a folder around it excluded.
fn refuse_excluded(source: &Source, root: &Path, place: &Path) -> Result<(), String> {
    let holds = |folder: &&String| below_of(place, &root.join(folder)).is_some();
    let Some(folder) = source.excluded.iter().find(holds) else {
        return Ok(());
    };
    let at = source.shown_place();
    Err(format!(
        "That folder cannot be added: {folder} is excluded from {at}. Remove it from the \
         excluded folders of {at}, then add the folder again."
    ))
}

/// Whether the ignore list of `source`, whose top folder is `root`, keeps
/// all that is in `folder` out of it.
fn leaves_out(source: &Source, root: &Path, folder: &Path) -> bool {
    below_of(folder, root).is_some_and(|below| {
        !below.as_os_str().is_empty() && ignored_in(source, root).holds_nothing_of(names_in(&below))
    })
}

/// The names in a path below a source's top folder.
fn names_in(below: &Path) -> impl Iterator<Item = &str> {
    below.iter().filter_map(|name| name.to_str())
}

/// Adds a source to the settings (not yet saved) and returns its volume. It
/// takes the place of the folder sources inside it, except those on its
/// ignore list: these stay sources of their own.
/// Refused, with the message for the user, when it is part of a source
/// already.
fn add_source(
    index: &Index,
    settings: &mut Settings,
    d: &DriveInfo,
    below: Option<&Path>,
    by_switch: bool,
) -> Result<VolumeId, String> {
    let key = key_of(d.id);
    let below = below
        .filter(|b| !b.as_os_str().is_empty())
        .map(|b| b.display().to_string())
        .unwrap_or_default();
    let mut replaces = Vec::new();
    // A folder chosen at another mount of the drive (Linux) is another one:
    // its path below that mount says nothing about this one's.
    let here = |o: &&Source| {
        cfg!(windows) || !o.is_folder() || Path::new(&o.place) == d.root.join(&o.below)
    };
    let place = if below.is_empty() {
        d.root.clone()
    } else {
        d.root.join(&below)
    };
    let new = Source {
        drive: key.clone(),
        below: below.clone(),
        by_switch,
        place: place.display().to_string(),
        ..Source::default()
    };
    let others = settings.sources.iter().filter(|o| o.drive == key);
    for other in others.filter(here) {
        let p = &other.place;
        let other_place = d.root.join(&other.below);
        refuse_excluded(other, &other_place, &place)?;
        if leaves_out(other, &other_place, &place) || leaves_out(&new, &place, &other_place) {
            continue;
        }
        if !other.is_folder() {
            return Err(if below.is_empty() {
                "That drive is already indexed.".to_owned()
            } else {
                format!("That folder is already indexed as part of the drive {p}.")
            });
        }
        let holds = below.is_empty() || within(&other.below, &below);
        if !below.is_empty() && within(&below, &other.below) {
            return Err(if holds {
                "That folder is already indexed.".to_owned()
            } else {
                format!("That folder is already indexed as part of {p}.")
            });
        }
        if holds {
            replaces.push(other.volume);
        }
    }
    Ok(push_replacing(index, settings, new, replaces))
}

/// Adds `new`, which takes the place of the sources `replaces`, to the
/// settings.
fn push_replacing(
    index: &Index,
    settings: &mut Settings,
    mut new: Source,
    replaces: Vec<u32>,
) -> VolumeId {
    let sources = settings.sources.iter();
    let replaced: Vec<&Source> = sources.filter(|x| replaces.contains(&x.volume)).collect();
    take_exclusions(&mut new, &replaced);
    let v = next_volume(index, settings);
    (new.volume, new.replaces) = (v, replaces);
    settings.sources.push(new);
    VolumeId(v)
}

/// A volume number for a new source, never given before: see
/// `Settings::next_volume`.
fn next_volume(index: &Index, settings: &mut Settings) -> u32 {
    let v = settings
        .sources
        .iter()
        .map(|s| s.volume)
        .chain(index.volumes().iter().map(|v| v.id.0))
        .max()
        .map_or(1, |m| m.saturating_add(1))
        .max(settings.next_volume)
        .max(1);
    settings.next_volume = v.saturating_add(1);
    v
}

/// Whether the network folder can become a source of `owner`, and the
/// sources it would take the place of: their own folders inside it.
/// Refused, with the message for the user, when it overlaps another
/// network source in another way.
pub(crate) fn may_add_network(
    s: &crate::settings::SettingsFile,
    folder: &fs_network::Folder,
    owner: &str,
) -> Result<Vec<u32>, String> {
    if !s.is_writable() {
        return Err(s.not_writable());
    }
    let key = fs_network::key_of(&folder.path);
    let mut replaces = Vec::new();
    for other in s.settings.sources.iter().filter(|o| o.is_network()) {
        let p = other.shown_place();
        refuse_excluded(other, Path::new(&other.place), Path::new(&folder.path))?;
        return Err(match fs_network::overlap(&key, &other.drive) {
            Some(Overlap::Same) => "That folder is already indexed.".to_owned(),
            Some(Overlap::Inside) => format!("That folder is already indexed as part of {p}."),
            Some(Overlap::Holds) if other.owner == owner => {
                replaces.push(other.volume);
                continue;
            }
            Some(Overlap::Holds) => {
                format!("A folder inside it is already indexed ({p}) by another user.")
            }
            None => continue,
        });
    }
    Ok(replaces)
}

/// Makes a network folder that was opened a source, belonging to `owner`
/// (the account that asked), with the username and sealed password to
/// remember (empty: none).
pub(crate) fn add_network_folder(
    shared: &Shared,
    folder: &fs_network::Folder,
    owner: &str,
    (user, password): (String, String),
) -> Result<VolumeId, String> {
    let v = {
        let _drives = shared.drives();
        let mut s = shared.settings();
        let replaces = may_add_network(&s, folder, owner)?;
        let new = Source {
            drive: fs_network::key_of(&folder.path),
            place: folder.path.clone(),
            owner: owner.to_owned(),
            share: folder.share.clone(),
            user,
            password,
            ..Source::default()
        };
        let v = push_replacing(&shared.index, &mut s.settings, new, replaces);
        if let Err(e) = save(shared, &s) {
            s.settings.sources.retain(|x| x.volume != v.0);
            return Err(e);
        }
        v
    };
    shared
        .log
        .info(format!("{}: network folder added", folder.path));
    reconcile(shared);
    Ok(v)
}

/// How often a network source is scanned again.
pub(crate) fn set_rescan_minutes(shared: &Shared, v: VolumeId, minutes: u32) -> Result<(), String> {
    let mut s = shared.settings();
    if !s.is_writable() {
        return Err(s.not_writable());
    }
    let Some(src) = s.settings.sources.iter_mut().find(|x| x.volume == v.0) else {
        return Err(UNKNOWN.into());
    };
    if !src.is_network() || !fs_network::SCHEDULED {
        return Err("Only network folders on Linux are scanned again on a schedule.".into());
    }
    let before = src.rescan_minutes.replace(minutes);
    if let Err(e) = save(shared, &s) {
        if let Some(src) = s.settings.sources.iter_mut().find(|x| x.volume == v.0) {
            src.rescan_minutes = before;
        }
        return Err(e);
    }
    drop(s);
    // A running indexer starts again with the new schedule.
    rescan(shared, v);
    Ok(())
}

/// A path as compared for "the same drive": without separators at the end,
/// upper and lower case aside on Windows.
fn same_place(a: &Path, b: &Path) -> bool {
    parts(a) == parts(b)
}

/// Saves the settings after a change; the error as the message for the
/// user.
pub(crate) fn save(shared: &Shared, s: &crate::settings::SettingsFile) -> Result<(), String> {
    s.save().map_err(|e| {
        shared.log.error(format!("settings not saved: {e}"));
        format!("The setting could not be saved: {e}. Check the free space on its drive, then try again.")
    })
}

/// Makes a whole drive, given by its top folder, a source.
pub(crate) fn add_drive(shared: &Shared, root: &str) -> Result<VolumeId, String> {
    let v = {
        let drives = shared.drives();
        let d = drives
            .seen
            .iter()
            .find(|d| same_place(&d.root, Path::new(root)))
            .cloned()
            .ok_or(NOT_CONNECTED)?;
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        let v = add_source(&shared.index, &mut s.settings, &d, None, false)?;
        if let Err(e) = save(shared, &s) {
            s.settings.sources.retain(|x| x.volume != v.0);
            return Err(e);
        }
        v
    };
    shared.log.info(format!("{root}: drive added"));
    reconcile(shared);
    Ok(v)
}

/// Whether the path leads to a server: a share path (Windows), or a folder
/// on a network mount (Linux, by the mount list).
fn on_a_server(p: &Path) -> bool {
    use std::path::Prefix::{DeviceNS, UNC, VerbatimUNC};
    match p.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), UNC(..) | VerbatimUNC(..) | DeviceNS(_))
        }
        _ => cfg!(target_os = "linux") && fs_network::on_network_mount(p),
    }
}

/// Makes a folder, given by its full path, a source. A drive's top folder
/// makes the whole drive one.
pub(crate) fn add_folder(shared: &Shared, path: &str) -> Result<VolumeId, String> {
    let p = PathBuf::from(path);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Enter the folder's full path.".into());
    }
    // Before it is touched: the service would wait for the server, and
    // sign in there as this computer.
    if on_a_server(&p) {
        return Err("That folder is on a server. Add it with \"Add network folder…\".".into());
    }
    if !shared.is_folder(&p) {
        return Err(
            "That folder does not exist or cannot be opened. Choose another folder.".into(),
        );
    }
    let v = {
        let drives = shared.drives();
        // The drive holding it: the one with the longest top folder that
        // holds it (a mount point inside another drive is its own drive).
        let (d, below) = drives
            .seen
            .iter()
            .filter_map(|d| below_of(&p, &d.root).map(|b| (d, b)))
            .max_by_key(|(d, _)| parts(&d.root).len())
            .map(|(d, b)| (d.clone(), b))
            .ok_or("That folder is not on a connected drive. Connect the drive, then add the folder again.")?;
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        let v = add_source(&shared.index, &mut s.settings, &d, Some(&below), false)?;
        if let Err(e) = save(shared, &s) {
            s.settings.sources.retain(|x| x.volume != v.0);
            return Err(e);
        }
        v
    };
    shared.log.info(format!("{path}: folder added"));
    reconcile(shared);
    Ok(v)
}

/// Stops indexing a source and drops its entries and its settings.
pub(crate) fn remove_source(shared: &Shared, v: VolumeId) -> Result<(), String> {
    let mut drives = shared.drives();
    let place;
    let mut around = Vec::new();
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        let Some(pos) = s.settings.sources.iter().position(|x| x.volume == v.0) else {
            return Err(UNKNOWN.into());
        };
        // Changed only once saved: a failed save leaves everything as it was.
        let before = s.settings.clone();
        let src = s.settings.sources.remove(pos);
        if !s.settings.sources.iter().any(|x| x.drive == src.drive) {
            s.settings.drives.remove(&src.drive);
        }
        // A source around it has its files again, unless its own list
        // leaves them out. What was excluded stays so.
        let gone = Path::new(&src.place);
        for x in &mut s.settings.sources {
            let root = PathBuf::from(&x.place);
            let own = own_sources_in(&before, x, &root);
            if own.iter().any(|p| same_place(p, gone)) && !leaves_out(x, &root, gone) {
                around.push(VolumeId(x.volume));
                exclude(x, &src, &src.excluded);
            }
            keep_exclusions(x, &src);
        }
        if let Err(e) = save(shared, &s) {
            s.settings = before;
            return Err(e);
        }
        place = src.place;
    }
    drop_volume(shared, &mut drives, v);
    drop(drives);
    forget_text(shared, place);
    for v in around {
        rescan(shared, v);
    }
    Ok(())
}

/// Turns the ignore list of a whole drive on or off. The drive is read
/// again; its old entries are searched meanwhile.
pub(crate) fn set_ignore_list(shared: &Shared, v: VolumeId, on: bool) -> Result<(), String> {
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        let Some(at) = s.settings.sources.iter().position(|x| x.volume == v.0) else {
            return Err(UNKNOWN.into());
        };
        // A folder has no ignore list: nothing is changed.
        if s.settings.sources[at].is_folder() {
            return Ok(());
        }
        if s.settings.sources[at].index_all != on {
            return Ok(());
        }
        s.settings.sources[at].index_all = !on;
        if let Err(e) = save(shared, &s) {
            s.settings.sources[at].index_all = on;
            return Err(e);
        }
    }
    read_again(shared, &mut shared.drives(), v);
    // At once: a drive that is away must be read in full when it is back,
    // also after a power cut.
    shared.changed();
    shared.save_index();
    Ok(())
}

/// Reads a source again from scratch, once its drive is there.
fn read_again(shared: &Shared, drives: &mut Drives, v: VolumeId) {
    if rescan_in(shared, drives, v) {
        return;
    }
    // Not there now: without its place in the journal the NTFS reader
    // reads the drive in full when it is back.
    let cursor = shared.index.cursor(v);
    if let Some(c) = cursor.and_then(|c| fs_ntfs::Cursor::from_bytes(&c)) {
        shared.index.set_cursor(v, c.drive.to_cursor());
    }
}

/// A folder given for "Excluded folders", below the top folder of `source`;
/// `None` when it is not inside it.
fn chosen_below(source: &Source, folder: &str) -> Option<String> {
    let path = Path::new(folder);
    let plain = |c: Component| matches!(c, Component::Normal(_));
    let below = if path.is_absolute() {
        below_of(path, Path::new(&source.place))?
    } else {
        path.to_path_buf()
    };
    (!below.as_os_str().is_empty() && below.components().all(plain))
        .then(|| below.display().to_string())
}

/// Sets the excluded folders of a source, each a full path or below its top
/// folder. What was indexed in a new one is gone at once, and so is a source
/// inside it; the source is then read again. Those it has that are not in
/// `known`, the folders the window knows of, stay.
pub(crate) fn set_excluded(
    shared: &Shared,
    v: VolumeId,
    folders: &[String],
    known: &[String],
) -> Result<(), String> {
    let mut drives = shared.drives();
    let (before, after, added);
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        before = s.settings.clone();
        let Some(source) = before.sources.iter().find(|x| x.volume == v.0) else {
            return Err(UNKNOWN.into());
        };
        let (mut inside, mut outside) = (Vec::new(), Vec::new());
        for folder in folders {
            match chosen_below(source, folder) {
                Some(below) => inside.push(below),
                None => outside.push(folder.as_str()),
            }
        }
        if !outside.is_empty() {
            return Err(format!(
                "These folders are not inside {}: {}. Choose folders inside it.",
                source.shown_place(),
                outside.join(", ")
            ));
        }
        let known: Vec<String> = known
            .iter()
            .filter_map(|folder| chosen_below(source, folder))
            .collect();
        let is_known = |f: &String| known.iter().any(|k| same_place(Path::new(k), Path::new(f)));
        inside.extend(source.excluded.iter().filter(|f| !is_known(f)).cloned());
        added = change_excluded(&mut s.settings, source, outermost(inside));
        if s.settings == before {
            return Ok(());
        }
        if let Err(e) = save(shared, &s) {
            s.settings = before;
            return Err(e);
        }
        after = s.settings.clone();
    }
    for old in &before.sources {
        let id = VolumeId(old.volume);
        let Some(new) = after.sources.iter().find(|x| x.volume == old.volume) else {
            let root = path_of(shared, id);
            drop_volume(shared, &mut drives, id);
            shared
                .log
                .info(format!("{root}: removed, it is in an excluded folder"));
            continue;
        };
        let root = Path::new(&old.place);
        let (was, is) = (
            excluded_in(&before, old, root),
            excluded_in(&after, new, root),
        );
        let without = |a: &[PathBuf], b: &[PathBuf]| -> Vec<PathBuf> {
            let missing = a.iter().filter(|x| !b.iter().any(|y| same_place(x, y)));
            missing.cloned().collect()
        };
        let newly = without(&is, &was);
        if newly.is_empty() && without(&was, &is).is_empty() {
            continue;
        }
        read_again(shared, &mut drives, id);
        let below = newly.iter().filter_map(|folder| below_of(folder, root));
        drop_entries(&shared.index, id, &below.collect::<Vec<_>>());
    }
    drop(drives);
    shared.changed();
    if !added.is_empty() {
        shared.images.place_changed(Place::Excluded);
    }
    // At once: a drive that is away is not read again after a power cut.
    shared.save_index();
    Ok(())
}

/// Puts `chosen` in the place of the excluded folders of `source` in the
/// settings (not yet saved), and in those of a source that is to take its
/// place, and removes the sources inside them. Gives the full paths of the
/// new ones.
fn change_excluded(settings: &mut Settings, source: &Source, chosen: Vec<String>) -> Vec<String> {
    let same = |a: &str, b: &str| same_place(Path::new(a), Path::new(b));
    let without = |a: &[String], b: &[String]| -> Vec<String> {
        let missing = a.iter().filter(|x| !b.iter().any(|y| same(x, y)));
        missing.cloned().collect()
    };
    let added = without(&chosen, &source.excluded);
    let removed = without(&source.excluded, &chosen);
    let root = Path::new(&source.place);
    settings.sources.retain(|x| {
        let below = below_source(source, root, x, "").filter(|_| x.volume != source.volume);
        let in_one = |below: PathBuf| {
            let mut added = added.iter();
            added.any(|folder| below_of(&below, Path::new(folder)).is_some())
        };
        !below.is_some_and(in_one)
    });
    let left: Vec<String> = settings.sources.iter().map(|x| x.drive.clone()).collect();
    settings.drives.retain(|drive, _| left.contains(drive));
    for x in &mut settings.sources {
        if x.volume == source.volume {
            x.excluded.clone_from(&chosen);
        } else if x.replaces.contains(&source.volume) {
            let root = PathBuf::from(&x.place);
            let gone: Vec<PathBuf> = removed
                .iter()
                .filter_map(|folder| below_source(x, &root, source, folder))
                .collect();
            x.excluded
                .retain(|e| !gone.iter().any(|g| same_place(g, Path::new(e))));
            exclude(x, source, &added);
        }
    }
    let full = added.iter().map(|folder| root.join(folder));
    full.map(|folder| folder.display().to_string()).collect()
}

/// Drops the entries of folders below a source's top folder, and all in them.
fn drop_entries(index: &Index, v: VolumeId, below: &[PathBuf]) {
    let names = |folder: &PathBuf| -> Vec<String> {
        let names = folder.iter().map(|name| name.to_string_lossy());
        names.map(|name| name.into_owned()).collect()
    };
    let folders: Vec<_> = below.iter().map(names).collect();
    index.remove_folders(v, &folders, !cfg!(windows));
}

/// What plugins read from the files of a removed source is deleted.
fn forget_text(shared: &Shared, place: String) {
    if !place.is_empty() {
        shared.images.place_changed(Place::Removed(place));
    }
}

/// Stops a source's indexer and drops its entries.
fn drop_volume(shared: &Shared, drives: &mut Drives, v: VolumeId) {
    if let Some(mut p) = drives.present.remove(&v) {
        drop_next(&shared.index, &mut p);
        if let Some(ix) = p.indexer {
            let_go(ix);
        }
    }
    drives.known.remove(&v);
    drives.noticed.remove(&v);
    drives.network.remove(&v);
    shared.index.remove_volume(v);
    shared.changed();
}

/// The two switches of Settings > Indexing. Turning "Index all hard drives and SSDs"
/// on makes every fixed drive there a source, in the place of folders on it;
/// turning it off removes the sources the switches added and brings those
/// folders back.
pub(crate) fn set_indexing(shared: &Shared, fixed: bool, add_new: bool) -> Result<(), String> {
    let mut drives = shared.drives();
    let mut removed = Vec::new();
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        // Changed only once saved: a failed save leaves everything as it was.
        let before = s.settings.clone();
        let was = s.settings.fixed_drives;
        s.settings.fixed_drives = fixed;
        s.settings.add_new_fixed_drives = add_new;
        s.settings.first_start_answered = true;
        if fixed && !was {
            if !drives.polled {
                drives.fixed_at_first_look = true;
            }
            add_fixed(shared, &drives.seen, &mut s.settings);
        }
        if !fixed && was {
            let settings = &mut s.settings;
            let (gone, kept) = std::mem::take(&mut settings.sources)
                .into_iter()
                .partition::<Vec<_>, _>(|x| x.by_switch);
            settings.sources = kept;
            removed = gone
                .iter()
                .map(|x| (VolumeId(x.volume), x.place.clone()))
                .collect();
            for drive in gone {
                for x in &mut settings.sources {
                    keep_exclusions(x, &drive);
                }
                for back in restored(&drive) {
                    let volume = next_volume(&shared.index, settings);
                    settings.sources.push(Source { volume, ..back });
                }
            }
            let left: Vec<String> = settings.sources.iter().map(|x| x.drive.clone()).collect();
            settings.drives.retain(|k, _| left.contains(k));
        }
        if let Err(e) = save(shared, &s) {
            s.settings = before;
            return Err(e);
        }
    }
    for (v, place) in removed {
        let root = path_of(shared, v);
        drop_volume(shared, &mut drives, v);
        forget_text(shared, place);
        shared.log.info(format!("{root}: fixed drive removed"));
    }
    drop(drives);
    reconcile(shared);
    Ok(())
}

/// The folders that come back when the drive a switch added is removed, with
/// what is excluded from the drive. One in an excluded folder does not.
fn restored(drive: &Source) -> Vec<Source> {
    let back = drive.restore.iter();
    let back = back.filter(|below| !drive.excluded.iter().any(|e| within(below, e)));
    back.map(|below| {
        let mut folder = Source {
            drive: drive.drive.clone(),
            place: Path::new(&drive.place).join(below).display().to_string(),
            below: below.clone(),
            without_plugins: drive.without_plugins.clone(),
            ..Source::default()
        };
        exclude(&mut folder, drive, &drive.excluded);
        folder
    })
    .collect()
}

/// Makes every fixed drive in `seen` a source, unless it already is one.
fn add_fixed(shared: &Shared, seen: &[DriveInfo], settings: &mut Settings) {
    for d in seen.iter().filter(|d| !d.removable) {
        let key = key_of(d.id);
        if !settings.known_fixed.contains(&key) {
            settings.known_fixed.push(key.clone());
        }
        if add_source(&shared.index, settings, d, None, true).is_ok() {
            let root = root_text(d);
            shared.log.info(format!("{root}: fixed drive added"));
        }
    }
}

/// "Index all hard drives and SSDs" was turned on before the drives were first looked
/// at: the fixed drives found now are added, if the switch is still on.
fn add_fixed_at_first_look(shared: &Shared) {
    let drives = shared.drives();
    let mut s = shared.settings();
    if !s.is_writable() || !s.settings.fixed_drives {
        return;
    }
    add_fixed(shared, &drives.seen, &mut s.settings);
    if let Err(e) = s.save() {
        shared.log.error(format!("settings not saved: {e}"));
    }
}

/// The top folder of the drive a folder source is on, and the folder's names
/// below it; `None` for other sources and drives that are not NTFS.
fn ntfs_folder(shared: &Shared, v: VolumeId, info: &DriveInfo) -> Option<(PathBuf, Vec<String>)> {
    if !cfg!(windows) || pick(&info.file_system, true) != Reader::Ntfs {
        return None;
    }
    let s = shared.settings();
    let mut sources = s.settings.sources.iter();
    let source = sources.find(|x| x.volume == v.0 && x.is_folder() && !x.is_network())?;
    let names: Vec<String> = Path::new(&source.below)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let drive = info.root.ancestors().nth(names.len())?;
    Some((drive.to_path_buf(), names))
}

/// A folder followed on an NTFS drive.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OnDrive {
    volume: VolumeId,
    info: DriveInfo,
    /// Its names below the drive's top folder.
    names: Vec<String>,
    reader: Reader,
    /// The scans done and the indexers started, once it is listed.
    listed: Option<(u64, u64)>,
}

/// The folders followed on one NTFS drive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Judged {
    top: PathBuf,
    folders: Vec<OnDrive>,
    /// Another folder on it is not there now.
    missing: bool,
}

/// The folders on every NTFS drive that are judged together. One the NTFS
/// reader failed on is left out, and so is one still out of sight.
fn folders_on_drives(shared: &Shared) -> HashMap<String, Judged> {
    let drives = shared.drives();
    let mut found: HashMap<String, Judged> = HashMap::new();
    for (v, p) in &drives.present {
        if p.whole || p.by_folders || shared.index.is_hidden(*v) {
            continue;
        }
        let Some((top, names)) = ntfs_folder(shared, *v, &p.info) else {
            continue;
        };
        let started = drives.started.get(v).copied().unwrap_or(0);
        let on = found.entry(key_of(p.info.id)).or_default();
        on.top = top;
        on.folders.push(OnDrive {
            volume: *v,
            info: p.info.clone(),
            names,
            reader: p.indexer.as_ref().map_or(Reader::Generic, Running::reader),
            listed: p
                .indexer
                .as_ref()
                .filter(|ix| ix.ready())
                .map(|ix| (ix.scans(), started)),
        });
    }
    let s = shared.settings();
    for x in &s.settings.sources {
        if x.is_folder()
            && !x.is_network()
            && !drives.present.contains_key(&VolumeId(x.volume))
            && let Some(on) = found.get_mut(&x.drive)
        {
            on.missing = true;
        }
    }
    found
}

/// The reader for all folders followed on an NTFS drive with `records` file
/// records: each folder's reader now and, once it is listed, its files and
/// folders. `None` while folders not listed or `missing` could decide it.
fn reader_for_folders(
    folders: &[(Reader, Option<u64>)],
    missing: bool,
    records: u64,
) -> Option<Reader> {
    let some_ntfs = folders.iter().any(|f| f.0 == Reader::Ntfs);
    let now = if some_ntfs {
        Reader::Ntfs
    } else {
        Reader::Generic
    };
    let total = folders.iter().filter_map(|f| f.1).sum();
    let reader = reader_for_size(total, records, now);
    let all_listed = !missing && folders.iter().all(|f| f.1.is_some());
    (reader == Reader::Ntfs || all_listed).then_some(reader)
}

/// Looks at the size of all folders followed on each NTFS drive together,
/// after every start and full scan and when one came or went, and starts the
/// other reader for those that have the wrong one. Until it is ready a
/// folder is searched and followed as before.
fn fit_readers(shared: &Shared) {
    let on_drives = folders_on_drives(shared);
    let due: Vec<Judged> = {
        let mut drives = shared.drives();
        let due = on_drives
            .iter()
            .filter(|(k, on)| drives.judged.get(*k) != Some(on));
        let due = due.map(|(_, on)| on.clone()).collect();
        drives.judged = on_drives;
        due
    };
    for on in due {
        fit_drive(shared, on);
    }
}

fn fit_drive(shared: &Shared, on: Judged) {
    let sized = |folders: &[OnDrive]| -> Vec<(Reader, Option<u64>)> {
        let entries = |v| shared.index.volume_stats(v).map_or(0, |s| s.0) as u64;
        let one = |f: &OnDrive| (f.reader, f.listed.map(|_| entries(f.volume)));
        folders.iter().map(one).collect()
    };
    let mut folders = on.folders;
    let readers = sized(&folders);
    // Too small whatever the drive holds, and none to be changed back: the
    // drive is not asked.
    if readers.iter().all(|f| f.0 == Reader::Generic)
        && reader_for_folders(&readers, on.missing, 0) != Some(Reader::Ntfs)
    {
        return;
    }
    let names: Vec<Vec<String>> = folders.iter().map(|f| f.names.clone()).collect();
    let opener = shared.opener();
    let asked = fs_ntfs::usable(opener.as_ref(), &on.top)
        .and_then(|n| Ok((n, followable(opener.as_ref(), &on.top, &names)?)));
    let (records, can) = match asked {
        Ok(asked) => asked,
        Err(e) => {
            shared.log.info(format!(
                "{}: NTFS reader not used ({e}); folders are scanned instead",
                on.top.display()
            ));
            return;
        }
    };
    let missing = on.missing || can.contains(&None);
    let mut can = can.into_iter();
    folders.retain(|_| can.next() == Some(Some(true)));
    let readers = sized(&folders);
    let Some(reader) = reader_for_folders(&readers, missing, records) else {
        return;
    };
    let total: u64 = readers.iter().filter_map(|f| f.1).sum();
    folders.retain(|f| f.listed.is_some() && f.reader != reader);
    let Some(id) = folders.first().map(|f| f.info.id) else {
        return;
    };
    // Held until all are started, so that they share one read.
    let together = together_on(shared, &key_of(id));
    for f in folders {
        change_reader(shared, f, &on.top, reader, &together, total);
    }
}

/// Whether the NTFS reader is not tried again on a folder once it stopped
/// for the reason `why`: not when Windows asked for the drive, which may
/// stay all the same. Then the folder's own reader starts again too, and the
/// folders are judged again.
fn counts_against(why: &str) -> bool {
    why != fs_generic::REMOVAL
}

/// For the log.
fn name_of(reader: Reader) -> &'static str {
    match reader {
        Reader::Ntfs => "NTFS reader",
        Reader::Generic => "folder scan",
    }
}

/// Starts `reader` beside the one the folder has.
fn change_reader(
    shared: &Shared,
    f: OnDrive,
    drive: &Path,
    reader: Reader,
    together: &Arc<fs_ntfs::Together>,
    total: u64,
) {
    let v = f.volume;
    // Not removed, gone, scanned again or changing already.
    let same = |p: &Present| {
        let now = p.indexer.as_ref().map(Running::reader);
        p.info == f.info && now == Some(f.reader) && p.next.is_none()
    };
    if !shared.drives().present.get(&v).is_some_and(same) {
        return;
    }
    let started = start_beside(shared, &f, drive, reader, together);
    let (root, name) = (root_text(&f.info), name_of(reader));
    let mut drives = shared.drives();
    let p = drives.present.get_mut(&v).filter(|p| same(p));
    match (started, p) {
        (Ok(next), Some(p)) => {
            shared.log.info(format!(
                "{root}: {total} entries in the folders of its drive; read again by the {name}"
            ));
            p.next = Some(next);
        }
        (Ok(next), None) => {
            let_go(next.1);
            shared.index.remove_volume(next.0);
        }
        (Err(e), p) => {
            shared.log.info(format!("{root}: {name} not used ({e})"));
            if let Some(p) = p {
                p.by_folders |= reader == Reader::Ntfs;
            }
        }
    }
}

/// The common read for the folders of a drive that start now: the one of
/// those still waiting for theirs, or a new one.
fn together_on(shared: &Shared, drive: &str) -> Arc<fs_ntfs::Together> {
    let mut drives = shared.drives();
    drives.together.retain(|_, t| t.strong_count() > 0);
    if let Some(there) = drives.together.get(drive).and_then(Weak::upgrade) {
        return there;
    }
    let new = Arc::new(fs_ntfs::Together::default());
    drives
        .together
        .insert(drive.to_owned(), Arc::downgrade(&new));
    new
}

#[cfg(windows)]
use fs_ntfs::followable;

/// Folders have the folder scan on Linux.
#[cfg(not(windows))]
fn followable(
    _opener: Option<&Arc<dyn fs_ntfs::Opener>>,
    _top: &Path,
    folders: &[Vec<String>],
) -> std::io::Result<Vec<Option<bool>>> {
    Ok(vec![Some(false); folders.len()])
}

/// Starts `reader` for the folder in a hidden volume of its own.
fn start_beside(
    shared: &Shared,
    folder: &OnDrive,
    drive: &Path,
    reader: Reader,
    together: &Arc<fs_ntfs::Together>,
) -> std::io::Result<(VolumeId, Running)> {
    let (info, names) = (&folder.info, folder.names.clone());
    let (id, left_out) = {
        let mut s = shared.settings();
        let id = next_volume(&shared.index, &mut s.settings);
        let left_out = left_out_of(shared, &s.settings, folder.volume, &info.root);
        (VolumeId(id), left_out)
    };
    let root = root_text(info);
    let volume = VolumeInfo {
        id,
        root: root.clone(),
        separator: MAIN_SEPARATOR,
        label: root,
        root_key: ROOT_KEY,
    };
    if shared.index.add_hidden_volume(volume).is_err() {
        return Err(std::io::Error::other("no room in the index"));
    }
    shared.index.set_cursor(id, info.id.to_cursor());
    shared.index.set_state(id, VolumeState::Updating);
    let started = match reader {
        Reader::Ntfs => start_ntfs(shared, id, drive, names, &left_out, Some(together)),
        Reader::Generic => start_generic(shared, id, &info.root, left_out, None),
    };
    if started.is_err() {
        shared.index.remove_volume(id);
    }
    Ok((id, started?))
}

/// Puts the other reader's volume in the place of the folder's old one, in
/// one step, once it is ready. An NTFS reader that failed is not tried again
/// until the folder is.
fn finish_changing_readers(shared: &Shared) {
    let mut drives = shared.drives();
    if drives.replace_after.is_some_and(|at| Instant::now() < at) {
        return;
    }
    let mut ready = Vec::new();
    for (v, p) in drives.present.iter_mut() {
        let Some((new, ix)) = &p.next else {
            continue;
        };
        if !ix.is_running() {
            let why = ix.failure().unwrap_or_else(|| "no reason given".into());
            shared.log.warn(format!(
                "{}: the {} stopped ({why}); the reader before it stays",
                root_text(&p.info),
                name_of(ix.reader())
            ));
            p.by_folders |= ix.reader() == Reader::Ntfs && counts_against(&why);
            drop_next(&shared.index, p);
        } else if ix.ready() && shared.index.state(*new) == Some(VolumeState::Online) {
            ready.push((*v, *new));
        }
    }
    if ready.is_empty() {
        return;
    }
    {
        let mut s = shared.settings();
        let before = s.settings.clone();
        for (old, new) in &ready {
            let renumber = |v: &mut u32| {
                if *v == old.0 {
                    *v = new.0;
                }
            };
            for x in &mut s.settings.sources {
                renumber(&mut x.volume);
                x.replaces.iter_mut().for_each(renumber);
            }
        }
        if save(shared, &s).is_err() {
            s.settings = before;
            drives.replace_after = Some(Instant::now() + shared.timing.restart_max);
            return;
        }
    }
    for (old, new) in ready {
        shared.index.take_over(new, &[old]);
        let Some(mut p) = drives.present.remove(&old) else {
            continue;
        };
        if let Some(ix) = p.indexer.take() {
            let_go(ix);
        }
        p.indexer = p.next.take().map(|(_, ix)| ix);
        p.told_ready = false;
        let reader = p.indexer.as_ref().map(Running::reader);
        shared.log.info(format!(
            "{}: followed by the {} from now on",
            root_text(&p.info),
            reader.map_or("", name_of)
        ));
        drives.present.insert(new, p);
        drives.known.remove(&old);
        *drives.started.entry(new).or_default() += 1;
    }
    shared.changed();
    drop(drives);
    // The settings name the new volumes only: the saved index follows at once.
    shared.save_index();
}

/// Starts the source's indexer: the NTFS reader for a whole NTFS drive it
/// can read and for a folder that had it before, else the folder scan,
/// which `by_folders` asks for.
fn start_indexer(
    shared: &Shared,
    v: VolumeId,
    info: &DriveInfo,
    whole: bool,
    by_folders: bool,
) -> Option<Running> {
    let root = root_text(info);
    let (left_out, owner) = {
        let s = shared.settings();
        let network = s
            .settings
            .sources
            .iter()
            .find(|x| x.volume == v.0 && x.is_network())
            .map(|x| (x.owner.clone(), x.rescan_minutes()));
        (left_out_of(shared, &s.settings, v, &info.root), network)
    };
    if let Some((owner, minutes)) = owner {
        // The mount gone since it was last reached (Linux): its mount point
        // is an empty local folder, not the share.
        if !fs_network::on_network_mount(&info.root) {
            shared.log.info(format!(
                "{root}: network folder not indexed: its mount is gone"
            ));
            return None;
        }
        fit_root_key(shared, v, fs_generic::ROOT_KEY);
        // Linux: scanned again on the source's schedule (0 on Windows,
        // where the share reports its changes).
        let rescan_every =
            (minutes > 0).then(|| shared.timing.rescan_minute.saturating_mul(minutes));
        let config = fs_generic::Config {
            excluded: left_out.folders,
            ignored: left_out.ignored,
            buffer_bytes: fs_network::SHARE_BUFFER_BYTES,
            thread_hook: fs_network::thread_hook(&owner),
            rescan_every,
            network_mount: cfg!(target_os = "linux").then(|| {
                fs_generic::MountCheck(std::sync::Arc::new(|p: &std::path::Path| {
                    fs_network::on_network_mount(p)
                }))
            }),
            ..fs_generic::Config::default()
        };
        return match Indexer::start(shared.index.clone(), v, info.root.clone(), config) {
            Ok(ix) => Some(Running::Generic(ix)),
            Err(e) => {
                shared
                    .log
                    .warn(format!("{root}: network folder not indexed: {e}"));
                None
            }
        };
    }
    let ntfs = if by_folders {
        None
    } else if whole {
        (pick(&info.file_system, true) == Reader::Ntfs).then(|| (info.root.clone(), Vec::new()))
    } else {
        let mut volumes = shared.index.volumes().into_iter();
        let had_it = volumes.any(|x| x.id == v && x.root_key != ROOT_KEY);
        ntfs_folder(shared, v, info).filter(|_| had_it)
    };
    if let Some((drive, names)) = ntfs {
        // Folders of a drive share the full read that follows a start.
        let together = (!whole).then(|| together_on(shared, &key_of(info.id)));
        let started = fs_ntfs::usable(shared.opener().as_ref(), &drive)
            .and_then(|_| start_ntfs(shared, v, &drive, names, &left_out, together.as_ref()));
        match started {
            Ok(ix) => return Some(ix),
            Err(e) => shared.log.info(format!(
                "{root}: NTFS reader not used ({e}); folders are scanned instead"
            )),
        }
    }
    fit_root_key(shared, v, fs_generic::ROOT_KEY);
    match start_generic(shared, v, &info.root, left_out, None) {
        Ok(ix) => Some(ix),
        Err(e) => {
            shared
                .log
                .error(format!("{root}: indexer not started: {e}"));
            None
        }
    }
}

/// fs-ntfs with the change journal, for the drive with the top folder
/// `drive` or the folder `names` below it. The volume gets fs-ntfs's top folder
/// key only once the drive and its journal are known to work, so a drive
/// that falls back to the folder scan keeps its entries meanwhile.
#[cfg(windows)]
fn start_ntfs(
    shared: &Shared,
    v: VolumeId,
    drive: &Path,
    names: Vec<String>,
    left_out: &LeftOut,
    together: Option<&Arc<fs_ntfs::Together>>,
) -> std::io::Result<Running> {
    let config = fs_ntfs::Config {
        excluded: left_out.folders.clone(),
        ignored: left_out.ignored.clone(),
        top: names,
        together: together.cloned(),
        opener: shared.opener(),
        ..fs_ntfs::Config::default()
    };
    let ix = fs_ntfs::Indexer::start_then(
        shared.index.clone(),
        v,
        drive.to_path_buf(),
        config,
        |top| fit_root_key(shared, v, top),
    )?;
    shared.log.info(format!(
        "{}: read from the NTFS file table, changes from the change journal",
        path_of(shared, v)
    ));
    Ok(Running::Ntfs(ix))
}

/// fs-ntfs's full read, fs-generic following the changes (Linux: the
/// drivers write no change journal). Whole drives only.
#[cfg(not(windows))]
fn start_ntfs(
    shared: &Shared,
    v: VolumeId,
    root: &Path,
    _names: Vec<String>,
    left_out: &LeftOut,
    _together: Option<&Arc<fs_ntfs::Together>>,
) -> std::io::Result<Running> {
    let (opener, ignored) = (shared.opener(), left_out.ignored.clone());
    let read: Arc<fs_generic::ReadAll> = Arc::new(move |root: &Path, excluded: &[PathBuf]| {
        fs_ntfs::full_read_of(opener.as_ref(), root, excluded, &ignored)
    });
    fit_root_key(shared, v, fs_ntfs::record::ROOT);
    start_generic(
        shared,
        v,
        root,
        left_out.clone(),
        Some(fs_generic::FullRead(read)),
    )
}

fn start_generic(
    shared: &Shared,
    v: VolumeId,
    root: &Path,
    left_out: LeftOut,
    full_read: Option<fs_generic::FullRead>,
) -> std::io::Result<Running> {
    let from_table = full_read.is_some();
    let config = fs_generic::Config {
        excluded: left_out.folders,
        ignored: left_out.ignored,
        full_read,
        names: shared.names(),
        ..fs_generic::Config::default()
    };
    let ix = Indexer::start(shared.index.clone(), v, root.to_path_buf(), config)?;
    if from_table {
        shared
            .log
            .info(format!("{}: read from the NTFS file table", root.display()));
    }
    Ok(Running::Generic(ix))
}

/// Gives the volume the top folder key `key` of the reader about to start.
/// A volume saved under the other reader's keys is made again, empty, with
/// its place, drive and state, for the coming full read to fill.
fn fit_root_key(shared: &Shared, v: VolumeId, key: u64) {
    let index = &shared.index;
    let Some(info) = index.volumes().into_iter().find(|x| x.id == v) else {
        return;
    };
    if info.root_key == key {
        return;
    }
    let (cursor, state, hidden) = (index.cursor(v), index.state(v), index.is_hidden(v));
    let was_empty = index.volume_stats(v).is_none_or(|s| s.0 == 0);
    index.remove_volume(v);
    let root = info.root.clone();
    let info = VolumeInfo {
        root_key: key,
        ..info
    };
    if add_as(index, info, hidden).is_err() {
        shared
            .log
            .error(format!("{root}: could not be read again from the start"));
        return;
    }
    if let Some(c) = cursor {
        // The drive alone: the empty volume holds nothing up to the place
        // in the journal.
        let drive = fs_ntfs::Cursor::from_bytes(&c).map(|c| c.drive.to_cursor());
        index.set_cursor(v, drive.unwrap_or(c));
    }
    if let Some(s) = state {
        index.set_state(v, s);
    }
    shared.changed();
    if !was_empty {
        shared
            .log
            .info(format!("{root}: read again under the other reader's keys"));
    }
}

/// Whether `old`, inside the source `new` that has been read, stays a
/// source of its own: its reader did not go into that folder, as behind a
/// link, where another drive is mounted, or when the list leaves it out.
fn stays_beside(index: &Index, new: &Source, old: &Source) -> bool {
    if leaves_out(new, Path::new(&new.place), Path::new(&old.place)) {
        return true;
    }
    if index
        .volume_stats(VolumeId(old.volume))
        .is_none_or(|(n, _)| n == 0)
    {
        return false;
    }
    let Some(way) = below_of(Path::new(&old.place), Path::new(&new.place)) else {
        return false;
    };
    let names: Vec<_> = way
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    index.ends_empty(VolumeId(new.volume), &names)
}

/// Puts sources that are read now in the place of those they replace, in
/// one step. One with nothing left to replace is shown as it is.
fn settle_replacing(shared: &Shared) {
    let mut drives = shared.drives();
    if drives.replace_after.is_some_and(|at| Instant::now() < at) {
        return;
    }
    let mut done: Vec<(VolumeId, Vec<VolumeId>)> = Vec::new();
    {
        let mut s = shared.settings();
        let before = s.settings.clone();
        for new in before.sources.iter().filter(|x| !x.replaces.is_empty()) {
            let v = VolumeId(new.volume);
            let old: Vec<&Source> = before
                .sources
                .iter()
                .filter(|x| new.replaces.contains(&x.volume))
                .collect();
            let waits = !old.is_empty();
            let indexer = drives.present.get(&v).and_then(|p| p.indexer.as_ref());
            let ready = indexer.is_some_and(Running::ready)
                && shared.index.state(v) == Some(VolumeState::Online);
            if !ready && waits {
                continue;
            }
            let old: Vec<&Source> = old
                .into_iter()
                .filter(|x| !stays_beside(&shared.index, new, x))
                .collect();
            // Of a folder and one inside it, the outer comes back.
            let restore: Vec<String> = old
                .iter()
                .filter(|x| !x.below.is_empty())
                .filter(|x| {
                    let mut others = old.iter().filter(|o| o.volume != x.volume);
                    !others.any(|o| within(&x.below, &o.below))
                })
                .map(|x| x.below.clone())
                .collect();
            let sources = &mut s.settings.sources;
            sources.retain(|x| !old.iter().any(|o| o.volume == x.volume));
            for x in sources.iter_mut().filter(|x| x.volume == new.volume) {
                x.replaces.clear();
                if x.by_switch {
                    x.restore.clone_from(&restore);
                }
            }
            done.push((v, old.iter().map(|x| VolumeId(x.volume)).collect()));
        }
        if done.is_empty() {
            return;
        }
        let used: Vec<String> = s.settings.sources.iter().map(|x| x.drive.clone()).collect();
        s.settings.drives.retain(|drive, _| used.contains(drive));
        if save(shared, &s).is_err() {
            s.settings = before;
            drives.replace_after = Some(Instant::now() + shared.timing.restart_max);
            return;
        }
    }
    for (v, old) in done {
        shared.index.take_over(v, &old);
        for old in old {
            let (new, before) = (path_of(shared, v), path_of(shared, old));
            drop_volume(shared, &mut drives, old);
            shared
                .log
                .info(format!("{new}: takes the place of {before}"));
        }
    }
    shared.changed();
    drop(drives);
    // The settings name the new sources only: the saved index follows at once.
    shared.save_index();
}

fn backoff(shared: &Shared, failures: u32) -> Duration {
    let t = &shared.timing;
    let doubled = t
        .restart_first
        .saturating_mul(1 << failures.saturating_sub(1).min(16));
    doubled.min(t.restart_max)
}

/// An indexer to be started.
struct Due {
    v: VolumeId,
    info: DriveInfo,
    whole: bool,
    by_folders: bool,
    /// The volume's state before it was marked as updating.
    before: Option<VolumeState>,
}

/// Starts the indexers that are due: for sources just there, rescans, and
/// (after a wait) indexers that stopped by themselves while their drive is
/// there. It happens outside the drives lock, and for a network folder on a
/// thread of its own: its server may take long to answer, or never do.
fn look_after_indexers(shared: &Arc<Shared>) {
    let mut due = Vec::new();
    {
        let mut drives = shared.drives();
        let drives = &mut *drives;
        for (v, p) in drives.present.iter_mut() {
            match &p.indexer {
                Some(ix) if ix.is_running() => {
                    if ix.ready() {
                        p.failures = 0;
                        if !p.told_ready {
                            p.told_ready = true;
                            if let Some(how) = ix.how_ready() {
                                let root = root_text(&p.info);
                                shared.log.info(format!("{root}: {how}"));
                            }
                        }
                    }
                }
                Some(_) => {
                    let ix = p.indexer.take().expect("just matched");
                    let why = ix.failure().unwrap_or_else(|| "no reason given".into());
                    if ix.table_failed() && !p.by_folders {
                        shared.log.warn(format!(
                            "{}: the NTFS file table could not be read ({why}); folders are \
                             scanned instead",
                            root_text(&p.info)
                        ));
                        p.by_folders = true;
                        p.retry_at = Some(Instant::now());
                        let_go(ix);
                        continue;
                    }
                    p.failures += 1;
                    let wait = backoff(shared, p.failures);
                    shared.log.warn(format!(
                        "{}: indexer stopped ({why}); starting again in {} s",
                        root_text(&p.info),
                        wait.as_secs()
                    ));
                    p.retry_at = Some(Instant::now() + wait);
                    let_go(ix);
                }
                None => {
                    if p.retry_at.is_some_and(|at| Instant::now() >= at) {
                        // Taken: no second start while this one is made.
                        p.retry_at = None;
                        // Marked here, under the drives lock: a drive that
                        // leaves from now on is marked offline after this,
                        // and the indexer never scans an offline volume.
                        let before = shared.index.state(*v);
                        shared.index.set_state(*v, VolumeState::Updating);
                        let due_now = Due {
                            v: *v,
                            info: p.info.clone(),
                            whole: p.whole,
                            by_folders: p.by_folders,
                            before,
                        };
                        due.push((due_now, drives.network.contains_key(v)));
                    }
                }
            }
        }
    }
    for (due, network) in due {
        if !network {
            start_due(shared, due);
            continue;
        }
        let v = due.v;
        let own = shared.clone();
        let started = thread::Builder::new()
            .name("network indexer start".into())
            .spawn(move || start_due(&own, due));
        if started.is_err()
            && let Some(p) = shared.drives().present.get_mut(&v)
        {
            p.retry_at = Some(Instant::now() + shared.timing.restart_max);
        }
    }
}

/// Starts one indexer and gives it to its source, if that still waits for
/// it.
fn start_due(shared: &Shared, due: Due) {
    let Due {
        v,
        info,
        whole,
        by_folders,
        before,
    } = due;
    let started = start_indexer(shared, v, &info, whole, by_folders);
    let mut drives = shared.drives();
    let drives = &mut *drives;
    match drives.present.get_mut(&v) {
        // Still the same drive, and nothing started meanwhile.
        Some(p) if p.info == info && p.indexer.is_none() && p.retry_at.is_none() => match started {
            Some(ix) => {
                p.indexer = Some(ix);
                p.told_ready = false;
                *drives.started.entry(v).or_default() += 1;
            }
            None => {
                // Not being scanned: the state from before, so the source
                // does not show as updating meanwhile. Not offline, though:
                // the drive is connected.
                if let Some(b) = before.filter(|b| !matches!(b, VolumeState::Offline { .. })) {
                    shared
                        .index
                        .update_state(v, |s| (s == VolumeState::Updating).then_some(b));
                }
                p.failures += 1;
                p.retry_at = Some(Instant::now() + backoff(shared, p.failures));
            }
        },
        // Left (and marked offline), removed or replaced meanwhile.
        _ => {
            if let Some(ix) = started {
                let_go(ix);
            }
        }
    }
}

/// Starts the source's indexer again from scratch (the drives thread
/// starts the new one within one poll). `false` if its drive is not there.
pub(crate) fn rescan(shared: &Shared, v: VolumeId) -> bool {
    rescan_in(shared, &mut shared.drives(), v)
}

fn rescan_in(shared: &Shared, drives: &mut Drives, v: VolumeId) -> bool {
    let Some(p) = drives.present.get_mut(&v) else {
        return false;
    };
    drop_next(&shared.index, p);
    p.by_folders = false;
    if let Some(ix) = p.indexer.take() {
        let_go(ix);
    }
    // The NTFS reader would read on from its saved place: without one it
    // reads the drive in full.
    shared.index.set_cursor(v, p.info.id.to_cursor());
    p.failures = 0;
    p.retry_at = Some(Instant::now());
    let root = root_text(&p.info);
    shared.log.info(format!("{root}: scanning again"));
    true
}

/// Unplugged sources: when each is forgotten. `(volume, label, seconds
/// left)`; `None` for kept for good. None while the settings could not be
/// read: which days the user chose is then not known.
fn offline_deadlines(shared: &Shared) -> Vec<(VolumeId, String, Option<i64>)> {
    let index = &shared.index;
    let settings = shared.settings();
    if !settings.is_writable() {
        return Vec::new();
    }
    index
        .volumes()
        .into_iter()
        .filter_map(|v| match index.state(v.id) {
            Some(VolumeState::Offline { last_seen }) => {
                let key = crate::source_key(&settings.settings, index, v.id);
                let left = settings
                    .settings
                    .forget_after(key.as_deref())
                    .map(|days| last_seen + i64::from(days) * DAY - now());
                Some((v.id, v.label, left))
            }
            _ => None,
        })
        .collect()
}

/// Notices for sources forgotten within the notice time.
pub(crate) fn forget_soon(shared: &Shared) -> Vec<Notice> {
    let within = i64::from(shared.timing.notice_days) * DAY;
    offline_deadlines(shared)
        .into_iter()
        .filter_map(|(v, label, left)| {
            let left = left?;
            (left > 0 && left <= within).then(|| Notice::DriveForgetSoon {
                volume: v.0,
                label,
                // Whole days, rounded up; `left` is above 0 here.
                days: ((left + DAY - 1) / DAY).clamp(1, i64::from(u32::MAX)) as u32,
            })
        })
        .collect()
}

fn housekeeping(shared: &Shared) {
    for (v, place, left) in offline_deadlines(shared) {
        if left.is_some_and(|l| l <= 0) {
            forget(shared, v);
            shared
                .log
                .info(format!("{place}: forgotten after its time"));
        }
    }
    let today = now().div_euclid(DAY);
    for n in forget_soon(shared) {
        let Notice::DriveForgetSoon { volume, .. } = &n else {
            continue;
        };
        let v = VolumeId(*volume);
        {
            let mut drives = shared.drives();
            if drives.noticed.get(&v) == Some(&today) {
                continue;
            }
            drives.noticed.insert(v, today);
        }
        shared.broadcast(&n);
    }
}

/// Forgets an unplugged source: it stops being a source, and its entries
/// and settings are dropped. `false` if its drive is there or it is
/// unknown.
pub(crate) fn forget(shared: &Shared, v: VolumeId) -> bool {
    if shared.drives().present.contains_key(&v) {
        return false;
    }
    if remove_source(shared, v).is_ok() {
        // With the last source it was to replace goes one that was never
        // read: it has no entries and no time of its own.
        let sources = shared.settings().settings.sources.clone();
        let there = |v: &u32| sources.iter().any(|x| x.volume == *v);
        for x in sources.iter().filter(|x| x.replaces.contains(&v.0)) {
            let new = VolumeId(x.volume);
            if !x.replaces.iter().any(there)
                && shared.index.state(new).is_none()
                && !shared.drives().present.contains_key(&new)
            {
                let _ = remove_source(shared, new);
            }
        }
        return true;
    }
    // A section of the index without a source (the settings could not be
    // read): its entries only.
    let mut drives = shared.drives();
    if drives.present.contains_key(&v) || shared.index.state(v).is_none() {
        return false;
    }
    drop_volume(shared, &mut drives, v);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_files_are_left_out_however_the_source_is_written() {
        let base = if cfg!(windows) { r"C:\" } else { "/" };
        let data = Path::new(base).join("Users").join("me").join("data");
        let opened = crate::copies::opened_folder(&data);
        let me = Path::new(base).join("Users").join("me");
        assert_eq!(opened_in(&data, &me).as_ref(), Some(&opened));
        assert_eq!(opened_in(&data, Path::new(base)).as_ref(), Some(&opened));
        assert_eq!(opened_in(&data, &Path::new(base).join("other")), None);
        // Windows tells no upper from lower case. The reader compares with
        // the source as it is written.
        let written = Path::new(base).join("users").join("ME");
        let below = Path::new("data").join(core_protocol::message::OPENED_FOLDER);
        let expected = cfg!(windows).then(|| written.join(below));
        let found = opened_in(&data, &written);
        assert_eq!(found, expected);
        assert_eq!(
            found.map(|f| f.into_os_string()),
            expected.map(|f| f.into_os_string())
        );
    }

    #[test]
    fn the_size_of_a_folder_decides_its_reader() {
        use Reader::{Generic, Ntfs};
        let of = reader_for_size;
        assert_eq!(of(100, 50_000, Generic), Generic);
        // At and around both limits.
        assert_eq!(of(9_999, 20_000, Generic), Generic);
        assert_eq!(of(10_000, 20_000, Generic), Ntfs);
        assert_eq!(of(10_000, 200_000, Generic), Ntfs);
        assert_eq!(of(10_000, 200_001, Generic), Generic);
        assert_eq!(of(400_000, 1_000_000, Generic), Ntfs);
        // It is kept down to half of either.
        assert_eq!(of(5_000, 20_000, Ntfs), Ntfs);
        assert_eq!(of(4_999, 20_000, Ntfs), Generic);
        assert_eq!(of(10_000, 400_000, Ntfs), Ntfs);
        assert_eq!(of(10_000, 400_001, Ntfs), Generic);
    }

    #[test]
    fn the_folders_of_a_drive_are_judged_together() {
        use Reader::{Generic, Ntfs};
        let of = |folders: &[(Reader, u64)], records| {
            let folders: Vec<_> = folders.iter().map(|f| (f.0, Some(f.1))).collect();
            reader_for_folders(&folders, false, records)
        };
        // None is large enough alone.
        let three = [(Generic, 4_000), (Generic, 5_900), (Generic, 100)];
        assert_eq!(of(&three, 200_000), Some(Ntfs));
        assert_eq!(of(&three, 200_001), Some(Generic));
        assert_eq!(of(&three[..2], 20_000), Some(Generic));
        // A small one beside a large one goes with it.
        assert_eq!(of(&[(Ntfs, 400_000), (Generic, 1)], 1_000_000), Some(Ntfs));
        // One taken away: kept down to half of either limit.
        assert_eq!(of(&[(Ntfs, 4_000), (Ntfs, 1_000)], 50_000), Some(Ntfs));
        assert_eq!(of(&[(Ntfs, 4_000), (Ntfs, 999)], 50_000), Some(Generic));
        assert_eq!(of(&[], 50_000), Some(Generic));
    }

    #[test]
    fn a_drive_asked_for_by_windows_does_not_count_against_its_folders() {
        assert!(!counts_against(fs_generic::REMOVAL));
        assert!(counts_against("the file table's own record is damaged"));
    }

    #[test]
    fn folders_not_listed_yet_are_waited_for_unless_the_others_are_enough() {
        use Reader::{Generic, Ntfs};
        let listing = (Generic, None);
        let of = |folders: &[_], missing| reader_for_folders(folders, missing, 100_000);
        assert_eq!(of(&[(Generic, Some(10_000)), listing], false), Some(Ntfs));
        assert_eq!(of(&[(Generic, Some(9_999)), listing], false), None);
        // Neither goes back while a folder is listed or not there.
        assert_eq!(of(&[(Ntfs, Some(10)), listing], false), None);
        assert_eq!(of(&[(Ntfs, Some(10))], true), None);
        assert_eq!(of(&[(Ntfs, Some(10))], false), Some(Generic));
    }

    fn mount(root: &str, serial: u64) -> DriveInfo {
        DriveInfo {
            root: PathBuf::from(root),
            id: DriveId { serial, size: 1 },
            file_system: "ext4".into(),
            removable: false,
        }
    }

    #[test]
    fn a_folder_stays_at_the_mount_it_was_chosen_at() {
        let seen = [mount("/", 7), mount("/mnt/two", 7), mount("/mnt/other", 8)];
        let folder = Source {
            drive: key_of(seen[1].id),
            below: "docs".into(),
            place: Path::new("/mnt/two").join("docs").display().to_string(),
            ..Source::default()
        };
        let at = |src: &Source, seen: &[DriveInfo], there: &[&str]| {
            let is = |p: &Path| there.iter().any(|t| Path::new(t) == p);
            place_of(src, seen, is).map(|(_, root)| root)
        };
        let second = Some(PathBuf::from("/mnt/two/docs"));
        let first = Some(PathBuf::from("/docs"));
        assert_eq!(at(&folder, &seen, &["/docs", "/mnt/two/docs"]), second);
        // Not there now: it waits, the other mount's folder is not taken.
        assert_eq!(at(&folder, &seen, &["/docs"]), None);
        // The drive mounted elsewhere since.
        assert_eq!(at(&folder, &seen[..1], &["/docs"]), first);
        let whole = Source {
            below: String::new(),
            place: "/mnt/two".into(),
            ..folder
        };
        assert_eq!(at(&whole, &seen, &[]), Some(PathBuf::from("/mnt/two")));
    }

    /// A folder on the list is a source of its own beside its drive,
    /// whichever comes first; with the drive's list off it is part of it. A
    /// folder has no list: one inside it is always part of it.
    #[test]
    fn a_folder_on_the_list_stays_a_source_of_its_own() {
        let drive = mount(&system_drive().display().to_string(), 7);
        let (listed, plain) = if cfg!(windows) {
            (r"Users\a\AppData\Local\Temp", r"Users\a\Documents")
        } else {
            ("home/a/.cache", "home/a/docs")
        };
        let index = Index::new();
        let add = |s: &mut Settings, below: Option<&str>| {
            add_source(&index, s, &drive, below.map(Path::new), false)
        };
        let own = |s: &Settings, v: VolumeId| left_out(s, v, &drive.root).folders;

        let mut s = Settings::default();
        let whole = add(&mut s, None).unwrap();
        assert!(add(&mut s, Some(plain)).is_err());
        add(&mut s, Some(listed)).unwrap();
        assert!(add(&mut s, Some(listed)).is_err(), "already there");
        assert_eq!(own(&s, whole), [drive.root.join(listed)]);

        let mut s = Settings::default();
        let first = add(&mut s, Some(listed)).unwrap();
        let second = add(&mut s, Some(plain)).unwrap();
        let whole = add(&mut s, None).unwrap();
        assert_eq!(s.sources[2].replaces, [second.0]);
        // The one it replaces is part of it from the start.
        assert_eq!(own(&s, whole), [drive.root.join(listed)]);
        let inside = left_out(&s, first, &drive.root.join(listed));
        assert!(inside.folders.is_empty());

        let mut s = Settings::default();
        add(&mut s, None).unwrap();
        s.sources[0].index_all = true;
        assert!(add(&mut s, Some(listed)).is_err());

        let account = Path::new(listed).components().next().unwrap();
        let account = account.as_os_str().to_str().unwrap();
        let mut s = Settings::default();
        add(&mut s, Some(account)).unwrap();
        assert!(add(&mut s, Some(listed)).is_err());
    }

    /// A path of this system from one written with `/`.
    fn at(path: &str) -> String {
        path.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    fn data() -> DriveInfo {
        let root = if cfg!(windows) { r"X:\" } else { "/mnt/data" };
        mount(root, 9)
    }

    fn set(s: &mut Settings, at: usize, folders: &[&str]) -> Vec<String> {
        let source = s.sources[at].clone();
        let folders = folders.iter().map(|f| self::at(f)).collect();
        change_excluded(s, &source, folders)
    }

    #[test]
    fn an_excluded_folder_is_inside_its_location() {
        let folder = Source {
            place: data().root.join("Work").display().to_string(),
            ..Source::default()
        };
        let of = |path: PathBuf| chosen_below(&folder, &path.display().to_string());
        let root = data().root;
        assert_eq!(of(root.join(at("Work/old/x"))), Some(at("old/x")));
        assert_eq!(of(PathBuf::from(at("old/x"))), Some(at("old/x")));
        for no in ["Work", "Workshop", "other"] {
            assert_eq!(of(root.join(no)), None, "{no}");
        }
        for no in ["", "..", "../other"] {
            assert_eq!(of(PathBuf::from(at(no))), None, "{no}");
        }
        assert_eq!(of(root.join(at("Work/../other"))), None);
        let one = ["a/b", "c", "a", "a/d"].map(at).to_vec();
        assert_eq!(outermost(one), ["c", "a"]);
    }

    #[test]
    fn a_location_takes_over_what_those_it_replaces_leave_out() {
        let (drive, index) = (data(), Index::new());
        let add = |s: &mut Settings, below: Option<&str>, by_switch| {
            let below = below.map(at);
            add_source(
                &index,
                s,
                &drive,
                below.as_deref().map(Path::new),
                by_switch,
            )
        };
        let mut s = Settings::default();
        add(&mut s, Some("Work/one"), false).unwrap();
        add(&mut s, Some("Work/two"), false).unwrap();
        set(&mut s, 0, &["old"]);
        s.sources[0].without_plugins = vec!["ocr".into(), "documents".into()];
        s.sources[1].without_plugins = vec!["documents".into()];
        let whole = add(&mut s, None, true).unwrap();
        assert_eq!(s.sources[2].excluded, [at("Work/one/old")]);
        assert_eq!(s.sources[2].without_plugins, ["documents"]);

        // Changed until the drive is read: it follows.
        set(&mut s, 0, &["new"]);
        assert_eq!(s.sources[2].excluded, [at("Work/one/new")]);
        let folders = left_out(&s, whole, &drive.root).folders;
        assert_eq!(folders, [drive.root.join(at("Work/one/new"))]);

        // The folders that come back have what the drive leaves out.
        let mut whole = s.sources[2].clone();
        whole.excluded = vec![at("Work/one/new"), at("Work/two")];
        whole.restore = vec![at("Work/one"), at("Work/two")];
        let back = restored(&whole);
        assert_eq!(back.len(), 1, "the other is in an excluded folder");
        assert_eq!(back[0].below, at("Work/one"));
        assert_eq!(back[0].excluded, ["new"]);
        assert_eq!(back[0].without_plugins, ["documents"]);
    }

    #[test]
    fn nothing_in_an_excluded_folder_is_a_location() {
        let (drive, index) = (data(), Index::new());
        let add = |s: &mut Settings, below: &str| {
            add_source(&index, s, &drive, Some(Path::new(&at(below))), false)
        };
        let mut s = Settings::default();
        add(&mut s, "Work").unwrap();
        set(&mut s, 0, &["old"]);
        let place = drive.root.join("Work").display().to_string();
        for inside in ["Work/old", "Work/old/x"] {
            assert_eq!(
                add(&mut s, inside).unwrap_err(),
                format!(
                    "That folder cannot be added: old is excluded from {place}. Remove it from \
                     the excluded folders of {place}, then add the folder again."
                )
            );
        }
        assert!(
            add(&mut s, "Work/older")
                .unwrap_err()
                .contains("as part of")
        );

        // One of its own beside the drive goes when it comes to be in one.
        let source = |volume, below: &str| Source {
            volume,
            drive: key_of(drive.id),
            below: at(below),
            place: drive.root.join(at(below)).display().to_string(),
            ..Source::default()
        };
        s.sources = vec![source(1, ""), source(2, "a/b"), source(3, "c")];
        let added = set(&mut s, 0, &["a", "c/d"]);
        let full = |below: &str| drive.root.join(at(below)).display().to_string();
        assert_eq!(added, [full("a"), full("c/d")]);
        let left: Vec<u32> = s.sources.iter().map(|x| x.volume).collect();
        assert_eq!(left, [1, 3]);
        // Excluded from the drive, it is left out of the folder it is in too.
        let folders = left_out(&s, VolumeId(3), &drive.root.join("c")).folders;
        assert_eq!(folders, [drive.root.join(at("c/d"))]);
        // The other way round the drive has nothing to read again for.
        set(&mut s, 0, &[]);
        set(&mut s, 1, &["e"]);
        assert!(excluded_in(&s, &s.sources[0], &drive.root).is_empty());
    }

    #[test]
    fn the_entries_of_a_folder_go_with_all_in_it() {
        let (index, v) = (Index::new(), VolumeId(1));
        let info = VolumeInfo {
            id: v,
            root: "/".into(),
            separator: '/',
            label: "/".into(),
            root_key: ROOT_KEY,
        };
        index.add_volume(info).unwrap();
        let entry = |key, parent, name: &str, is_dir| {
            index_store::Change::Upsert(index_store::NewEntry {
                key,
                parent,
                name: name.into(),
                size: 0,
                modified: 0,
                created: 0,
                is_dir,
                hidden: false,
                system: false,
            })
        };
        let entries = vec![
            entry(11, ROOT_KEY, "Work", true),
            entry(12, 11, "old", true),
            entry(13, 12, "a.txt", false),
            entry(14, 11, "b.txt", false),
        ];
        index.apply(v, entries);
        // As a drive read back from the disk that is not there: no lookup.
        index.set_state(v, VolumeState::Offline { last_seen: 0 });
        let drop = |folder: &str| drop_entries(&index, v, &[folder.into()]);
        drop("Work/none");
        assert_eq!(index.len(), 4);
        drop("Work/OLD");
        assert_eq!(index.len(), if cfg!(windows) { 2 } else { 4 });
        drop("Work/old");
        assert_eq!(index.len(), 2);
        assert_eq!(index.find_path(v, &["Work"]), None, "the lookup is let go");
    }

    #[test]
    fn only_whole_drives_have_an_ignore_list() {
        let top = system_drive().display().to_string();
        let whole = Source {
            drive: key_of(mount(&top, 7).id),
            place: top.clone(),
            ..Source::default()
        };
        let listed = if cfg!(windows) { "pagefile.sys" } else { "tmp" };
        let reads = |source: &Source| {
            let mut s = Settings::default();
            s.sources.push(source.clone());
            let out = left_out(&s, VolumeId(source.volume), Path::new(&source.place));
            !out.ignored.leaves_out([listed])
        };
        assert_eq!((ignore_list(&whole), reads(&whole)), (Some(true), false));
        let off = Source {
            index_all: true,
            ..whole.clone()
        };
        assert_eq!((ignore_list(&off), reads(&off)), (Some(false), true));
        let folder = Source {
            below: "code".into(),
            place: system_drive().join("code").display().to_string(),
            ..whole.clone()
        };
        let network = Source {
            drive: fs_network::key_of(r"\\nas\code"),
            place: r"\\nas\code".into(),
            ..Source::default()
        };
        for source in [folder, network] {
            assert_eq!((ignore_list(&source), reads(&source)), (None, true));
        }
        if !cfg!(windows) {
            let data = Source {
                place: "/mnt/data".into(),
                ..whole
            };
            assert_eq!(ignore_list(&data), None);
        }
    }

    /// A folder that was to become part of its drive stays a source of its
    /// own when the list has come to leave it out meanwhile.
    #[test]
    fn a_folder_left_out_by_now_is_not_replaced() {
        let drive = mount(&system_drive().display().to_string(), 7);
        let listed = if cfg!(windows) {
            r"Users\a\AppData\Local\Temp"
        } else {
            "home/a/.cache"
        };
        let index = Index::new();
        let mut s = Settings::default();
        add_source(&index, &mut s, &drive, Some(Path::new(listed)), false).unwrap();
        add_source(&index, &mut s, &drive, None, false).unwrap();
        s.sources[1].index_all = true;
        let stays = |s: &Settings| stays_beside(&index, &s.sources[1], &s.sources[0]);
        assert!(!stays(&s));
        s.sources[1].index_all = false;
        assert!(stays(&s));
    }

    #[test]
    fn paths_on_a_server_are_told_without_touching_them() {
        if cfg!(windows) {
            for p in [r"\\nas\photos", r"\\?\UNC\nas\photos\a", "//nas/photos/a"] {
                assert!(on_a_server(Path::new(p)), "{p}");
            }
            assert!(!on_a_server(Path::new(r"C:\photos")));
            assert!(!on_a_server(Path::new(r"\\?\C:\photos")));
        } else {
            assert!(!on_a_server(Path::new("/")));
        }
    }

    #[test]
    fn whole_ntfs_drives_get_the_ntfs_reader() {
        for fs in ["NTFS", "ntfs3", "ntfs", "fuseblk"] {
            assert_eq!(pick(fs, true), Reader::Ntfs, "{fs}");
            assert_eq!(pick(fs, false), Reader::Generic, "{fs} folder");
        }
        for fs in ["FAT32", "exFAT", "vfat", "ext4", "ntfs-3g", "ReFS", ""] {
            assert_eq!(pick(fs, true), Reader::Generic, "{fs}");
        }
    }
}

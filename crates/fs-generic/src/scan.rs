//! Lists a folder and everything below it, on all processor cores.

use std::fs::{self, Metadata};
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use index_store::NewEntry;
use index_store::ignore::{Ignored, Standing};

/// What a scan found.
#[derive(Debug, Default)]
pub struct Scan {
    pub entries: Vec<NewEntry>,
    /// Folders that could not be read (no access, damaged, too deep, gone
    /// meanwhile).
    pub skipped: u64,
    /// The folders among them that could not be listed at all.
    pub unread: Vec<PathBuf>,
    /// Names the index cannot hold (not valid Unicode).
    pub unnamed: u64,
    /// The drive or the connection to it was lost: this is a part of what
    /// there is.
    pub lost: bool,
}

impl Scan {
    fn join(mut self, other: Scan) -> Scan {
        if self.entries.len() < other.entries.len() {
            return other.join(self);
        }
        self.entries.extend(other.entries);
        self.skipped += other.skipped;
        self.unread.extend(other.unread);
        self.unnamed += other.unnamed;
        self.lost |= other.lost;
        self
    }
}

/// Lists everything below `dir`, which has the key `parent`. New keys are
/// taken from `keys`. Folders in `excluded` are left out with everything
/// inside them. Links and junctions are listed but never followed, so a
/// link loop cannot trap the scan.
pub fn scan(dir: &Path, parent: u64, keys: &AtomicU64, excluded: &[PathBuf]) -> Scan {
    let left_out = LeftOut::new(excluded, Ignored::default());
    walk(dir, parent, keys, &left_out, &Bounds::of(dir))
}

/// What is not indexed, with everything inside it.
#[derive(Debug, Default)]
pub(crate) struct LeftOut {
    /// Folders in [`path_key`] form.
    folders: Vec<String>,
    /// The list of temporary and system files.
    pub ignored: Ignored,
}

impl LeftOut {
    pub(crate) fn new(folders: &[PathBuf], ignored: Ignored) -> Self {
        Self {
            folders: folders.iter().map(|p| path_key(p)).collect(),
            ignored,
        }
    }

    /// Whether `path`, given in full, is one of the folders.
    fn is_folder(&self, path: &Path) -> bool {
        !self.folders.is_empty() && self.folders.contains(&path_key(path))
    }

    /// Whether one of the folders lies somewhere below the folder at `names`
    /// below the source's top folder `root`.
    pub(crate) fn folder_below(&self, root: &Path, names: &[&str]) -> bool {
        if self.folders.is_empty() {
            return false;
        }
        let full = path_key(&names.iter().fold(root.to_path_buf(), |p, n| p.join(n)));
        self.folders.iter().any(|x| {
            x.strip_prefix(full.as_str())
                .is_some_and(|rest| rest.starts_with(MAIN_SEPARATOR))
        })
    }

    /// Whether what lies at `names` below the source's top folder `root` is
    /// left out.
    pub(crate) fn holds(&self, root: &Path, names: &[&str]) -> bool {
        if self.ignored.leaves_out(names.iter().copied()) {
            return true;
        }
        if self.folders.is_empty() {
            return false;
        }
        let full = path_key(&names.iter().fold(root.to_path_buf(), |p, n| p.join(n)));
        self.folders.iter().any(|x| {
            full.strip_prefix(x.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(MAIN_SEPARATOR))
        })
    }
}

/// Folders gone into below the source's top at most; deeper ones count as
/// unreadable.
pub(crate) const MAX_DEPTH: usize = 512;

/// [`scan`] without what is `left_out`. `bounds`: where the scan may go
/// ([`Bounds`] of the source's top).
pub(crate) fn walk(
    dir: &Path,
    parent: u64,
    keys: &AtomicU64,
    left_out: &LeftOut,
    bounds: &Bounds,
) -> Scan {
    let Some(standing) = left_out.ignored.follow(bounds.names(dir)) else {
        return Scan::default();
    };
    let walk = Walk {
        keys,
        left_out,
        bounds,
        found: (0..rayon::current_num_threads())
            .map(|_| Mutex::default())
            .collect(),
        lost: AtomicBool::new(false),
    };
    let depth = bounds.depth(dir);
    rayon::scope(|s| walk.list(s, dir, parent, depth, &standing));
    let mut out = Scan::default();
    for found in walk.found {
        out = out.join(found.into_inner().unwrap_or_else(PoisonError::into_inner));
    }
    out.lost = walk.lost.into_inner();
    out
}

/// One scan. Every folder is a task of its own, so a deep one takes no
/// more stack than a shallow one.
struct Walk<'a> {
    keys: &'a AtomicU64,
    left_out: &'a LeftOut,
    bounds: &'a Bounds,
    /// What each thread found.
    found: Vec<Mutex<Scan>>,
    lost: AtomicBool,
}

impl Walk<'_> {
    fn list<'s>(
        &'s self,
        tasks: &rayon::Scope<'s>,
        dir: &Path,
        parent: u64,
        depth: usize,
        standing: &Standing,
    ) {
        if self.bounds.stopped() || self.lost.load(Ordering::Relaxed) {
            return;
        }
        let mut out = Scan::default();
        self.list_into(&mut out, tasks, dir, parent, depth, standing);
        let at = rayon::current_thread_index().unwrap_or(0) % self.found.len();
        let mut found = self.found[at]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *found = std::mem::take(&mut *found).join(out);
    }

    fn list_into<'s>(
        &'s self,
        out: &mut Scan,
        tasks: &rayon::Scope<'s>,
        dir: &Path,
        parent: u64,
        depth: usize,
        standing: &Standing,
    ) {
        let read = if depth > MAX_DEPTH {
            None
        } else {
            self.read(dir)
        };
        let Some(read) = read else {
            out.skipped = 1;
            out.unread.push(dir.to_path_buf());
            return;
        };
        for item in read {
            let item = match item {
                Ok(item) => item,
                Err(e) => {
                    self.failed(&e);
                    out.skipped += 1;
                    break;
                }
            };
            let file_name = item.file_name();
            let Some(name) = file_name.to_str() else {
                out.unnamed += 1;
                continue;
            };
            let Some(inside) = self.left_out.ignored.enter(standing, name) else {
                continue;
            };
            let path = dir.join(&file_name);
            if self.left_out.is_folder(&path) {
                continue;
            }
            if self.bounds.is_mount(&path) {
                let key = self.keys.fetch_add(1, Ordering::Relaxed);
                let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
                out.entries.push(mount_point(key, parent, name, is_dir));
                continue;
            }
            // On Windows this comes with the folder listing; no extra call.
            let md = match item.metadata() {
                Ok(md) => md,
                Err(e) => {
                    if e.kind() != io::ErrorKind::NotFound {
                        self.failed(&e);
                        out.skipped += u64::from(item.file_type().is_ok_and(|t| t.is_dir()));
                    }
                    continue;
                }
            };
            let key = self.keys.fetch_add(1, Ordering::Relaxed);
            let e = describe(key, parent, name, &md);
            if e.is_dir && self.bounds.followable(&md, &path) {
                tasks.spawn(move |tasks| self.list(tasks, &path, key, depth + 1, &inside));
            }
            out.entries.push(e);
        }
    }

    /// Opens a folder for listing; `None` when it cannot be read. One that
    /// fails as when a connection is lost is tried again.
    fn read(&self, dir: &Path) -> Option<fs::ReadDir> {
        for last in [false, false, true] {
            match self.bounds.read_dir(dir) {
                Ok(read) => return Some(read),
                // The top answers: this folder alone cannot be read.
                Err(e) if connection_lost(&e) && fs::read_dir(&self.bounds.top).is_ok() => {
                    if !last && !self.bounds.stopped() {
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
                Err(e) => {
                    self.failed(&e);
                    return None;
                }
            }
        }
        None
    }

    /// Notes whether what failed with `e` failed because the drive or the
    /// connection to it is lost.
    fn failed(&self, e: &io::Error) {
        let usual = matches!(
            e.kind(),
            io::ErrorKind::NotFound
                | io::ErrorKind::NotADirectory
                | io::ErrorKind::PermissionDenied
        );
        if connection_lost(e) || (!usual && fs::read_dir(&self.bounds.top).is_err()) {
            self.lost.store(true, Ordering::Relaxed);
        }
    }
}

/// Whether the system answered as it does when a drive or the connection
/// to a server is lost.
fn connection_lost(e: &io::Error) -> bool {
    #[cfg(windows)]
    // Not ready, no such path, share or device on the network, the network
    // name gone, timed out, device not connected, unreachable, aborted.
    const LOST: [i32; 14] = [
        21, 51, 53, 55, 59, 64, 67, 121, 1167, 1222, 1225, 1231, 1232, 1236,
    ];
    #[cfg(not(windows))]
    const LOST: [i32; 10] = [
        libc::ENOTCONN,
        libc::ETIMEDOUT,
        libc::EHOSTDOWN,
        libc::EHOSTUNREACH,
        libc::ENETDOWN,
        libc::ENETUNREACH,
        libc::ECONNABORTED,
        libc::ECONNRESET,
        libc::ESHUTDOWN,
        libc::ENODEV,
    ];
    e.raw_os_error().is_some_and(|code| LOST.contains(&code))
}

/// The entry of a folder or file something is mounted on, which is not
/// looked at: its server may be gone.
pub(crate) fn mount_point(key: u64, parent: u64, name: &str, is_dir: bool) -> NewEntry {
    NewEntry {
        key,
        parent,
        name: name.to_owned(),
        size: 0,
        modified: 0,
        created: 0,
        is_dir,
        hidden: name.starts_with('.'),
        system: false,
    }
}

/// How an excluded folder is compared: upper and lower case aside on
/// Windows, where file names ignore case.
pub(crate) fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.trim_end_matches(std::path::MAIN_SEPARATOR);
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

/// Seconds since 1970-01-01 00:00 UTC; 0 when the system has no such time.
fn secs(t: std::io::Result<SystemTime>) -> i64 {
    match t {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        },
        Err(_) => 0,
    }
}

/// An entry from what the file system reports, without following links.
pub(crate) fn describe(key: u64, parent: u64, name: &str, md: &Metadata) -> NewEntry {
    let (is_dir, hidden, system) = flags(name, md);
    NewEntry {
        key,
        parent,
        name: name.to_owned(),
        size: if is_dir { 0 } else { md.len() },
        modified: secs(md.modified()),
        created: secs(md.created()),
        is_dir,
        hidden,
        system,
    }
}

#[cfg(windows)]
const ATTR_HIDDEN: u32 = 0x2;
#[cfg(windows)]
const ATTR_SYSTEM: u32 = 0x4;
#[cfg(windows)]
const ATTR_DIRECTORY: u32 = 0x10;
#[cfg(windows)]
const ATTR_REPARSE_POINT: u32 = 0x400;

#[cfg(windows)]
fn flags(_name: &str, md: &Metadata) -> (bool, bool, bool) {
    use std::os::windows::fs::MetadataExt;
    let a = md.file_attributes();
    (
        a & ATTR_DIRECTORY != 0,
        a & ATTR_HIDDEN != 0,
        a & ATTR_SYSTEM != 0,
    )
}

#[cfg(not(windows))]
fn flags(name: &str, md: &Metadata) -> (bool, bool, bool) {
    (md.file_type().is_dir(), name.starts_with('.'), false)
}

/// Where a scan or watch below one top folder may go.
///
/// Windows: into every folder that is not a link or junction. Another
/// drive mounted in a folder is a junction, so it is never followed.
///
/// Linux: into every folder that is not a link and where nothing is
/// mounted, so another drive, a bind mount (another view of a folder,
/// which would be indexed twice or loop), /proc and /sys are left out,
/// while a btrfs subvolume that is not mounted separately is indexed. The
/// mount points come from `/proc/self/mountinfo`, read when the bounds
/// are made: at each full scan and when a watch starts. A mount made later
/// is noticed at the next full scan. When that list cannot be read, the
/// rule falls back to staying on the top's file system (device number),
/// and when that cannot be read either, no folder is gone into and the
/// scan counts as cut short.
#[derive(Debug, Clone)]
pub(crate) struct Bounds {
    /// The top folder as given; paths below it are compared from here.
    #[cfg_attr(windows, allow(dead_code))]
    top: PathBuf,
    /// Linux: the top's file system, or [`NO_DEVICE`].
    #[cfg_attr(windows, allow(dead_code))]
    device: u64,
    /// Linux: mount points below the top, relative to it; `None` when the
    /// list could not be read.
    #[cfg_attr(windows, allow(dead_code))]
    mounts: Option<std::collections::HashSet<PathBuf>>,
    /// Set when the scan is to end at once (its indexer stops): no further
    /// folder is listed.
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Linux: folders are opened through no link, wherever it stands: for
    /// an account that could put one in the way.
    #[cfg_attr(windows, allow(dead_code))]
    no_links: bool,
}

/// Where the system shows an open folder.
#[cfg(target_os = "linux")]
fn opened(folder: &std::os::fd::OwnedFd) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()))
}

/// The top's file system could not be read.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const NO_DEVICE: u64 = u64::MAX;

impl Bounds {
    #[cfg(windows)]
    pub(crate) fn of(top: &Path) -> Self {
        Self {
            top: top.to_path_buf(),
            device: 0,
            mounts: None,
            stop: None,
            no_links: false,
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn of(top: &Path) -> Self {
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::MetadataExt;
        // A link given as the top is followed: its target counts.
        let device = fs::metadata(top).map_or(NO_DEVICE, |m| m.dev());
        let mounts = fs::read("/proc/self/mountinfo").ok().map(|text| {
            // The list names real paths; the top may be given through a
            // link, so mount points are kept relative to the real top.
            let real = fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
            crate::mounts::parse(&text)
                .into_iter()
                .map(|m| PathBuf::from(std::ffi::OsString::from_vec(m.point)))
                .filter_map(|p| {
                    p.strip_prefix(&real)
                        .ok()
                        .filter(|r| !r.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                })
                .collect()
        });
        Self {
            top: top.to_path_buf(),
            device,
            mounts,
            stop: None,
            no_links: false,
        }
    }

    fn read_dir(&self, dir: &Path) -> io::Result<fs::ReadDir> {
        #[cfg(target_os = "linux")]
        if self.no_links {
            let open = self.open(dir)?;
            return fs::read_dir(opened(&open));
        }
        fs::read_dir(dir)
    }

    /// What the file system reports of `path`, a link not followed.
    pub(crate) fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        #[cfg(target_os = "linux")]
        if self.no_links && path != self.top {
            let (folder, name) = path
                .parent()
                .zip(path.file_name())
                .ok_or(io::ErrorKind::InvalidInput)?;
            let open = self.open(folder)?;
            return fs::symlink_metadata(opened(&open).join(name));
        }
        fs::symlink_metadata(path)
    }

    #[cfg(target_os = "linux")]
    fn open(&self, dir: &Path) -> io::Result<std::os::fd::OwnedFd> {
        let below = dir
            .strip_prefix(&self.top)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        crate::sys::open_folder(&self.top, below)
    }

    /// The same, for a scan that ends at once when `stop` is set.
    pub(crate) fn with_stop(self, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            stop: Some(stop),
            ..self
        }
    }

    /// The same, opening folders through no link.
    pub(crate) fn through_no_link(self) -> Self {
        Self {
            no_links: true,
            ..self
        }
    }

    fn stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|s| s.load(Ordering::Relaxed))
    }

    /// How many folders `dir` lies below the top.
    pub(crate) fn depth(&self, dir: &Path) -> usize {
        dir.strip_prefix(&self.top)
            .map_or(0, |rel| rel.components().count())
    }

    /// The names that lead from the top to `dir`.
    fn names<'d>(&self, dir: &'d Path) -> impl Iterator<Item = &'d str> {
        let below = dir.strip_prefix(&self.top).unwrap_or(Path::new(""));
        below.iter().filter_map(|name| name.to_str())
    }

    /// Whether something is mounted at `path` (Linux), by the mount list.
    pub(crate) fn is_mount(&self, path: &Path) -> bool {
        let Some(mounts) = self.mounts.as_ref().filter(|m| !m.is_empty()) else {
            return false;
        };
        path.strip_prefix(&self.top)
            .is_ok_and(|rel| mounts.contains(rel))
    }

    /// Whether the scan can tell where it may go; otherwise it goes into
    /// no folder and counts as cut short.
    pub(crate) fn usable(&self) -> bool {
        cfg!(windows) || self.mounts.is_some() || self.device != NO_DEVICE
    }

    /// Whether the folder at `path` (below the top, described by `md`,
    /// links not followed) is gone into.
    #[cfg(windows)]
    pub(crate) fn followable(&self, md: &Metadata, _path: &Path) -> bool {
        use std::os::windows::fs::MetadataExt;
        let a = md.file_attributes();
        a & ATTR_DIRECTORY != 0 && a & ATTR_REPARSE_POINT == 0
    }

    /// Whether the folder at `path` (below the top, described by `md`,
    /// links not followed) is gone into.
    #[cfg(not(windows))]
    pub(crate) fn followable(&self, md: &Metadata, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        if !md.file_type().is_dir() {
            return false;
        }
        match &self.mounts {
            Some(_) => !self.is_mount(path),
            None => self.device != NO_DEVICE && md.dev() == self.device,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_scan_lists_nothing() {
        let dir = std::env::current_dir().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let bounds = Bounds::of(&dir).with_stop(stop.clone());
        let keys = AtomicU64::new(1);
        let all = LeftOut::default();
        let found = walk(&dir, 0, &keys, &all, &bounds);
        assert!(found.entries.is_empty());
        assert_eq!(found.skipped, 0);
        stop.store(false, Ordering::Relaxed);
        assert!(!walk(&dir, 0, &keys, &all, &bounds).entries.is_empty());
    }

    /// A folder of its own for one test, empty.
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("centersearch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_mount_point_is_listed_and_not_looked_into() {
        let dir = test_dir("mount");
        fs::create_dir(dir.join("server")).unwrap();
        fs::write(dir.join("server").join("inside.txt"), "x").unwrap();
        fs::write(dir.join("beside.txt"), "x").unwrap();
        let bounds = Bounds {
            mounts: Some([PathBuf::from("server")].into()),
            ..Bounds::of(&dir)
        };
        let found = walk(&dir, 0, &AtomicU64::new(1), &LeftOut::default(), &bounds);
        let mut names: Vec<_> = found
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.is_dir, e.modified == 0))
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [("beside.txt", false, false), ("server", true, true)]
        );
        assert_eq!(found.skipped, 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// As when somebody puts a link in the place of a folder just found.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_is_opened_through_no_link_when_that_is_asked() {
        let dir = test_dir("no-link");
        fs::create_dir_all(dir.join("real").join("inside")).unwrap();
        fs::write(dir.join("real").join("inside").join("a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let strict = Bounds::of(&dir).through_no_link();
        let list = |below: &str, bounds: &Bounds| {
            let all = LeftOut::default();
            let found = walk(&dir.join(below), 0, &AtomicU64::new(1), &all, bounds);
            (found.entries.len(), found.skipped)
        };
        assert_eq!(list("real", &strict), (2, 0));
        for below in ["link", "link/inside"] {
            assert_eq!(list(below, &strict), (0, 1), "{below}");
        }
        assert_eq!(list("link/inside", &Bounds::of(&dir)), (1, 0));
        assert!(strict.metadata(&dir.join("real/inside/a.txt")).is_ok());
        assert!(strict.metadata(&dir.join("link/inside/a.txt")).is_err());
        assert!(strict.metadata(&dir.join("link")).unwrap().is_symlink());
        let through = Bounds::of(&dir.join("link")).through_no_link();
        assert_eq!(list("link", &through).0, 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folders_deeper_than_the_limit_count_as_unreadable() {
        let dir = test_dir("deep");
        let deep: PathBuf = std::iter::repeat_n("d", MAX_DEPTH + 40).collect();
        fs::create_dir_all(dir.join(&deep)).unwrap();
        let all = LeftOut::default();
        let found = walk(&dir, 0, &AtomicU64::new(1), &all, &Bounds::of(&dir));
        assert_eq!(found.entries.len(), MAX_DEPTH + 1);
        assert_eq!((found.skipped, found.unread.len()), (1, 1));
        assert!(!found.lost);
        // A new folder's depth counts from the source's top.
        let half: PathBuf = std::iter::repeat_n("d", MAX_DEPTH - 1).collect();
        let bounds = Bounds::of(&dir);
        let found = walk(&dir.join(half), 0, &AtomicU64::new(1), &all, &bounds);
        assert_eq!((found.entries.len(), found.skipped), (2, 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_lost_connection_is_told_from_a_folder_that_cannot_be_read() {
        #[cfg(windows)]
        let (gone, other) = ([64, 53, 21], [5, 3, 1392]);
        #[cfg(not(windows))]
        let (gone, other) = (
            [libc::EHOSTDOWN, libc::ETIMEDOUT, libc::ENOTCONN],
            [libc::EACCES, libc::ENAMETOOLONG, libc::EIO],
        );
        let dir = test_dir("lost");
        let (keys, bounds) = (AtomicU64::new(1), Bounds::of(&dir));
        let lost = |top: Bounds, code| {
            let walk = Walk {
                keys: &keys,
                left_out: &LeftOut::default(),
                bounds: &top,
                found: Vec::new(),
                lost: AtomicBool::new(false),
            };
            walk.failed(&io::Error::from_raw_os_error(code));
            walk.lost.into_inner()
        };
        assert!(gone.into_iter().all(|c| lost(bounds.clone(), c)));
        assert!(!other.into_iter().any(|c| lost(bounds.clone(), c)));
        // A damaged spot, and the top cannot be read any more either.
        fs::remove_dir_all(&dir).unwrap();
        assert!(lost(bounds, other[2]));
    }

    #[test]
    fn bounds_of_a_top() {
        let b = Bounds::of(Path::new("."));
        assert!(b.usable());
    }
}

//! fs-generic: scanning a drive into the index and following its changes.
//!
//! Runs on the small test folder: NTFS on Windows, the Linux VM's own file
//! system on Linux. On Windows the FAT32 and exFAT tests run on the test
//! disks, and say they are skipped when the disks are not attached. After
//! every step the index must equal a fresh listing of the folder.
//!
//! Listings write paths below the top folder with `\` on both systems.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::{ALPHABETS, test_dir};
use fs_generic::*;
use index_store::{Index, SearchRequest, SortKey, VolumeId, VolumeInfo, VolumeState};

const V: VolumeId = VolumeId(7);
const SEP: char = std::path::MAIN_SEPARATOR;

/// A path below a folder, written with `\` between its parts.
fn rel(path: &str) -> PathBuf {
    path.split('\\').collect()
}

/// An index with one volume whose top folder is `root`.
fn index_for(root: &Path) -> Arc<Index> {
    let index = Arc::new(Index::new());
    index
        .add_volume(VolumeInfo {
            id: V,
            root: root.display().to_string(),
            separator: SEP,
            label: "test".into(),
            root_key: ROOT_KEY,
        })
        .unwrap();
    index
}

/// Every entry as (path below root, folder or not, size).
type Listing = Vec<(String, bool, u64)>;

fn from_index(index: &Index, root: &Path) -> Listing {
    let mut req = SearchRequest::text("");
    req.sort = SortKey::Path;
    req.end = 100_000;
    let root = root.display().to_string();
    let mut out: Listing = index
        .search(&req)
        .rows
        .into_iter()
        .map(|r| {
            let folder = r.folder.strip_prefix(&root).unwrap_or(&r.folder);
            let folder = folder.trim_start_matches(SEP).replace(SEP, "\\");
            let path = if folder.is_empty() {
                r.name
            } else {
                format!("{folder}\\{}", r.name)
            };
            (path, r.is_dir, if r.is_dir { 0 } else { r.size })
        })
        .collect();
    out.sort();
    out
}

fn from_disk(root: &Path) -> Listing {
    fn walk(dir: &Path, rel: &str, out: &mut Listing) {
        // A folder that cannot be read is listed without what it holds.
        let Ok(items) = fs::read_dir(dir) else {
            return;
        };
        for item in items {
            let item = item.unwrap();
            let name = item.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}\\{name}")
            };
            let md = fs::symlink_metadata(item.path()).unwrap();
            let is_dir = md.is_dir() || md.file_type().is_symlink() && item.path().is_dir();
            out.push((path.clone(), is_dir, if is_dir { 0 } else { md.len() }));
            if md.is_dir() {
                walk(&item.path(), &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

/// Waits until the index matches the folder; fails with both listings.
fn settles(index: &Index, root: &Path, what: &str) {
    let start = Instant::now();
    loop {
        let (a, b) = (from_index(index, root), from_disk(root));
        if a == b {
            return;
        }
        if start.elapsed() > Duration::from_secs(15) {
            panic!("{what}: index and folder differ\nindex: {a:#?}\nfolder: {b:#?}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn write(path: &Path, bytes: usize) {
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

/// The settings the change tests run with: on Linux they force a fanotify
/// mark per folder (what an account other than root gets), or, run as
/// root, one mark for the whole file system; their `_with_inotify` twins
/// run the same steps with inotify.
fn tested() -> Config {
    let way = if whole_file_system() {
        WatchWay::FileSystem
    } else {
        WatchWay::FolderMarks
    };
    Config {
        watch_way: cfg!(target_os = "linux").then_some(way),
        ..Config::default()
    }
}

/// One mark can cover the whole file system of the test folder: as root,
/// and not in a btrfs subvolume, where Linux refuses it.
fn whole_file_system() -> bool {
    // "<id> <parent> <device> <folder in the file system> <mounted at> ...
    // - <file system> ..."; the last line for a place counts.
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let dir = test_dir("fsg-which-disk");
    let subvolume = mounts
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let at = fields.get(4).filter(|at| dir.starts_with(at))?;
            Some((at.len(), line.contains(" - btrfs ") && fields[3] != "/"))
        })
        .max_by_key(|(length, _)| *length)
        .is_some_and(|(_, subvolume)| subvolume);
    as_root() && !subvolume
}

/// The tests run as root (Linux).
fn as_root() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
    }
    #[cfg(not(unix))]
    false
}

/// Folders more than 512 deep count as unreadable, once; the rest of the
/// drive is listed and followed.
#[test]
fn a_folder_too_deep_does_not_stop_the_indexer() {
    let root = test_dir("fsg-deep").join("drive");
    let deep: PathBuf = std::iter::repeat_n("d", 560).collect();
    fs::create_dir_all(root.join(deep)).unwrap();
    let index = index_for(&root);
    let ix = start(&index, &root, tested());
    let skipped = || {
        ix.stats()
            .skipped
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert_eq!(skipped(), 1);
    let deep: PathBuf = std::iter::repeat_n("e", 560).collect();
    fs::create_dir_all(root.join(deep)).unwrap();
    write(&root.join("beside.txt"), 1);
    let begun = std::time::Instant::now();
    while index.find_path(V, &["beside.txt"]).is_none() || skipped() < 2 {
        assert!(begun.elapsed() < Duration::from_secs(20), "{}", skipped());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ix.is_running(), "{:?}", ix.stats().failure());
    drop(ix);
    fs::remove_dir_all(&root).unwrap();
}

/// Linux: the first way that works is used: as root one mark for the whole
/// file system, else a fanotify mark per folder; one set by the settings is
/// used or the indexer does not start.
#[cfg(target_os = "linux")]
#[test]
fn the_first_way_that_works_is_used() {
    let root = test_dir("fsg-ways").join("drive");
    fs::create_dir_all(root.join("a")).unwrap();
    let way = |config: Config| {
        let index = index_for(&root);
        Indexer::start(index, V, root.clone(), config).map(|ix| {
            assert!(ix.wait_ready(Duration::from_secs(30)));
            ix.stats().watch_way()
        })
    };
    let first = if whole_file_system() {
        WatchWay::FileSystem
    } else {
        WatchWay::FolderMarks
    };
    assert_eq!(way(Config::default()).unwrap(), Some(first));
    assert_eq!(way(with_inotify()).unwrap(), Some(WatchWay::Inotify));
    let forced = Config {
        watch_way: Some(WatchWay::FileSystem),
        ..Config::default()
    };
    if whole_file_system() {
        assert_eq!(way(forced).unwrap(), Some(WatchWay::FileSystem));
    } else if !as_root() {
        // Not allowed to an account other than root.
        assert_eq!(
            way(forced).err().map(|e| e.kind()),
            Some(std::io::ErrorKind::PermissionDenied)
        );
    }
}

/// [`tested`] with inotify instead.
#[cfg(target_os = "linux")]
fn with_inotify() -> Config {
    Config {
        watch_way: Some(WatchWay::Inotify),
        ..Config::default()
    }
}

/// Starts an indexer and waits for its first scan. On Linux, a way set by
/// the settings must be the way used.
fn start(index: &Arc<Index>, root: &Path, config: Config) -> Indexer {
    let way = config.watch_way;
    let ix = Indexer::start(index.clone(), V, root.to_path_buf(), config).unwrap();
    assert!(
        ix.wait_ready(Duration::from_secs(30)),
        "first scan never finished"
    );
    if cfg!(target_os = "linux") && way.is_some() {
        assert_eq!(ix.stats().watch_way(), way, "the way set is not used");
    }
    ix
}

#[test]
fn first_scan_lists_everything() {
    let base = test_dir("fsg-scan");
    let root = base.join("drive");
    fs::create_dir_all(root.join(rel("a\\b\\c"))).unwrap();
    write(&root.join("top.txt"), 10);
    write(&root.join(rel("a\\one.pdf")), 2000);
    write(&root.join(rel("a\\b\\c\\deep.bin")), 3);
    write(&root.join(rel("a\\b\\\u{E9}pi \u{3B1}.txt")), 7);
    fs::create_dir(root.join("empty")).unwrap();
    let index = index_for(&root);
    let ix = start(&index, &root, Config::default());
    assert_eq!(index.state(V), Some(VolumeState::Online));
    assert_eq!(from_index(&index, &root), from_disk(&root));
    assert_eq!(index.len(), 8);
    assert_eq!(
        ix.stats().scans.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        ix.stats()
            .skipped
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

/// A thread hook runs first on the threads the indexer works on (its scans
/// included), the calling thread is itself again once the indexer has
/// started, and what the hook returned is let go when the work ends.
#[test]
fn the_thread_hook_runs_on_the_indexers_threads() {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    thread_local!(static HOOKED: Cell<bool> = const { Cell::new(false) });
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            HOOKED.with(|h| h.set(false));
            LIVE.fetch_sub(1, SeqCst);
        }
    }
    let hook = ThreadHook(Arc::new(|| {
        HOOKED.with(|h| h.set(true));
        LIVE.fetch_add(1, SeqCst);
        Box::new(Held) as Box<dyn std::any::Any>
    }));
    let root = test_dir("fsg-hook").join("drive");
    fs::create_dir_all(root.join(rel("a\\b"))).unwrap();
    write(&root.join(rel("a\\b\\x.txt")), 1);
    let read_hooked = Arc::new(AtomicBool::new(false));
    let seen = read_hooked.clone();
    let read: Arc<ReadAll> = Arc::new(move |root: &Path, excluded: &[PathBuf]| {
        seen.store(HOOKED.with(Cell::get), SeqCst);
        let keys = AtomicU64::new(ROOT_KEY + 1);
        Ok(scan(root, ROOT_KEY, &keys, excluded).entries)
    });
    let index = index_for(&root);
    let config = Config {
        thread_hook: Some(hook),
        full_read: Some(FullRead(read)),
        ..tested()
    };
    let ix = start(&index, &root, config);
    assert!(read_hooked.load(SeqCst), "the scan ran without the hook");
    assert!(
        !HOOKED.with(Cell::get),
        "the calling thread kept the hook after the start"
    );
    assert_eq!(from_index(&index, &root), from_disk(&root));
    write(&root.join("new.txt"), 1);
    settles(&index, &root, "after a change");
    drop(ix);
    let start = Instant::now();
    while LIVE.load(SeqCst) != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{} hooks still held after the indexer ended",
            LIVE.load(SeqCst)
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Without change following, the folder is scanned again on the schedule
/// set: changes are in the index after the next scan, and each scan is
/// counted.
#[test]
fn a_scheduled_rescan_finds_changes() {
    use std::sync::atomic::Ordering::Relaxed;
    let root = test_dir("fsg-scheduled").join("drive");
    fs::create_dir_all(root.join("a")).unwrap();
    write(&root.join(rel("a\\one.txt")), 1);
    let index = index_for(&root);
    let config = Config {
        rescan_every: Some(Duration::from_millis(300)),
        ..Config::default()
    };
    let ix = start(&index, &root, config);
    write(&root.join("new.txt"), 2);
    fs::remove_file(root.join(rel("a\\one.txt"))).unwrap();
    settles(&index, &root, "after the next scan");
    assert!(ix.stats().scans.load(Relaxed) >= 2);
    assert!(ix.is_running());
}

/// Steps that land in one batch (found by the review of 2026-12-03): the
/// index must still match the folder afterwards, with nothing doubled,
/// lost or left behind.
#[test]
fn quick_steps_in_one_batch() {
    quick_steps("fsg-batch", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn quick_steps_in_one_batch_with_inotify() {
    quick_steps("fsg-batch-ino", with_inotify());
}

fn quick_steps(dir: &str, config: Config) {
    let base = test_dir(dir);
    let root = base.join("drive");
    fs::create_dir_all(root.join(rel("A\\inner"))).unwrap();
    fs::create_dir_all(root.join("B")).unwrap();
    fs::create_dir_all(root.join("D")).unwrap();
    write(&root.join("f.txt"), 1);
    write(&root.join("a.txt"), 1);
    write(&root.join(rel("A\\x.txt")), 1);
    write(&root.join(rel("A\\inner\\deep.txt")), 1);
    write(&root.join(rel("B\\x.txt")), 1);
    write(&root.join(rel("D\\c.txt")), 1);
    let index = index_for(&root);
    let config = Config {
        batch_wait: Duration::from_millis(500),
        ..config
    };
    let _ix = start(&index, &root, config);

    // Save by backup: rename, write anew, delete the backup.
    fs::rename(root.join("f.txt"), root.join("f.txt~")).unwrap();
    write(&root.join("f.txt"), 2);
    fs::remove_file(root.join("f.txt~")).unwrap();
    settles(&index, &root, "save by backup");

    // Renamed, then the new name deleted.
    fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    settles(&index, &root, "rename then delete");

    // A folder renamed and renamed back.
    fs::rename(root.join("A"), root.join("Z")).unwrap();
    fs::rename(root.join("Z"), root.join("A")).unwrap();
    settles(&index, &root, "rename and back");

    // Moved out of a folder, then the folder removed.
    fs::rename(root.join(rel("D\\c.txt")), root.join("c.txt")).unwrap();
    fs::remove_dir(root.join("D")).unwrap();
    settles(&index, &root, "move out then remove folder");

    // A folder deleted and another moved into its place.
    fs::remove_file(root.join(rel("B\\x.txt"))).unwrap();
    fs::remove_dir(root.join("B")).unwrap();
    fs::rename(root.join("A"), root.join("B")).unwrap();
    write(&root.join(rel("B\\x.txt")), 3);
    settles(&index, &root, "move into a deleted folder's place");

    // A folder made, filled, deleted and made again.
    fs::create_dir(root.join("N")).unwrap();
    write(&root.join(rel("N\\1.txt")), 1);
    fs::remove_file(root.join(rel("N\\1.txt"))).unwrap();
    fs::remove_dir(root.join("N")).unwrap();
    fs::create_dir(root.join("N")).unwrap();
    write(&root.join(rel("N\\2.txt")), 1);
    settles(&index, &root, "made, deleted, made again");
}

#[test]
fn changes_are_followed() {
    follow_changes(&test_dir("fsg-changes").join("drive"), tested());
}

#[cfg(target_os = "linux")]
#[test]
fn changes_are_followed_with_inotify() {
    follow_changes(&test_dir("fsg-changes-ino").join("drive"), with_inotify());
}

/// Create, grow, rename, change case, move and remove, each step compared
/// with the folder.
fn follow_changes(root: &Path, config: Config) {
    let root = root.to_path_buf();
    fs::create_dir_all(root.join("docs")).unwrap();
    write(&root.join(rel("docs\\a.txt")), 1);
    let index = index_for(&root);
    let ix = start(&index, &root, config);

    write(&root.join("new.txt"), 5);
    settles(&index, &root, "file created");

    write(&root.join("new.txt"), 500);
    settles(&index, &root, "file grew");

    fs::create_dir_all(root.join(rel("x\\y\\z"))).unwrap();
    write(&root.join(rel("x\\y\\z\\inside.txt")), 3);
    write(&root.join(rel("x\\y\\sibling.txt")), 4);
    settles(&index, &root, "folders with files created");

    fs::rename(root.join("new.txt"), root.join("renamed.txt")).unwrap();
    settles(&index, &root, "file renamed");

    fs::rename(root.join("renamed.txt"), root.join("RENAMED.txt")).unwrap();
    settles(&index, &root, "case of a file name changed");

    fs::rename(root.join("x"), root.join("X2")).unwrap();
    settles(&index, &root, "folder with contents renamed");

    fs::rename(root.join("X2"), root.join(rel("docs\\moved"))).unwrap();
    settles(&index, &root, "folder with contents moved into another");

    fs::rename(
        root.join(rel("docs\\a.txt")),
        root.join(rel("docs\\moved\\y\\a.txt")),
    )
    .unwrap();
    settles(&index, &root, "file moved deeper");

    fs::remove_file(root.join("RENAMED.txt")).unwrap();
    settles(&index, &root, "file removed");

    fs::remove_dir_all(root.join("docs")).unwrap();
    settles(&index, &root, "folder tree removed");

    // Removed and created again under the same name at once.
    fs::create_dir(root.join("again")).unwrap();
    write(&root.join(rel("again\\1.txt")), 1);
    settles(&index, &root, "folder created");
    fs::remove_dir_all(root.join("again")).unwrap();
    fs::create_dir(root.join("again")).unwrap();
    write(&root.join(rel("again\\2.txt")), 2);
    settles(&index, &root, "folder removed and created again");

    assert!(ix.is_running());
    assert_eq!(ix.stats().failure(), None);
}

#[test]
fn folders_moved_in_and_out_of_the_drive() {
    moves_in_and_out("fsg-moves", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn folders_moved_in_and_out_of_the_drive_with_inotify() {
    moves_in_and_out("fsg-moves-ino", with_inotify());
}

fn moves_in_and_out(dir: &str, config: Config) {
    let base = test_dir(dir);
    let root = base.join("drive");
    let outside = base.join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(outside.join(rel("tree\\sub"))).unwrap();
    write(&outside.join(rel("tree\\sub\\f.txt")), 9);
    write(&outside.join(rel("tree\\g.txt")), 8);
    let index = index_for(&root);
    let _ix = start(&index, &root, config);

    fs::rename(outside.join("tree"), root.join("tree")).unwrap();
    settles(&index, &root, "folder with contents moved in");

    fs::rename(root.join("tree"), outside.join("back")).unwrap();
    settles(&index, &root, "folder with contents moved out");
    assert!(index.is_empty());
}

/// A folder moved off the drive and another moved onto it, one right after
/// the other: two moves with one side each, not one move. Then a folder of
/// the old name made again, and a file removed from the folder that left:
/// the new folder keeps its file.
#[test]
fn moves_out_and_in_at_once() {
    out_and_in("fsg-out-in", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn moves_out_and_in_at_once_with_inotify() {
    out_and_in("fsg-out-in-ino", with_inotify());
}

fn out_and_in(dir: &str, config: Config) {
    let base = test_dir(dir);
    let (root, outside) = (base.join("drive"), base.join("outside"));
    fs::create_dir_all(root.join("x").join("inner")).unwrap();
    write(&root.join("x").join("inner").join("a.txt"), 1);
    fs::create_dir_all(outside.join("z").join("deep")).unwrap();
    write(&outside.join("z").join("deep").join("b.txt"), 2);
    let index = index_for(&root);
    let ix = start(&index, &root, config);

    fs::rename(root.join("x"), outside.join("x")).unwrap();
    fs::rename(outside.join("z"), root.join("z")).unwrap();
    settles(&index, &root, "one folder out, another in");

    fs::create_dir(root.join("x")).unwrap();
    write(&root.join("x").join("f.txt"), 3);
    settles(&index, &root, "a folder of the old name made again");
    fs::remove_file(outside.join("x").join("inner").join("a.txt")).unwrap();
    write(&outside.join("x").join("f.txt"), 1);
    fs::remove_file(outside.join("x").join("f.txt")).unwrap();
    thread::sleep(Duration::from_millis(500));
    settles(&index, &root, "files changed in the folder that left");
    assert!(ix.is_running());
}

/// Windows: reports lost from a tiny buffer. Linux: `inotify_limits`.
#[cfg(windows)]
#[test]
fn lost_reports_lead_to_a_fresh_scan() {
    let base = test_dir("fsg-overflow");
    let root = base.join("drive");
    fs::create_dir_all(&root).unwrap();
    let index = index_for(&root);
    // A tiny buffer, so reports are lost.
    let config = Config {
        buffer_bytes: 64,
        ..Config::default()
    };
    let ix = start(&index, &root, config);
    // Each report of a name this long is larger than the whole buffer.
    let long = "n".repeat(60);
    for i in 0..200 {
        write(&root.join(format!("{long}_{i:04}.txt")), 1);
    }
    settles(&index, &root, "after lost reports");
    assert!(
        ix.stats().scans.load(std::sync::atomic::Ordering::Relaxed) >= 2,
        "no fresh scan was made"
    );
}

#[test]
fn excluded_folders_are_left_out() {
    excluded("fsg-excluded", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn excluded_folders_are_left_out_with_inotify() {
    excluded("fsg-excluded-ino", with_inotify());
}

fn excluded(dir: &str, config: Config) {
    let base = test_dir(dir);
    let root = base.join("drive");
    fs::create_dir_all(root.join(rel("skip\\inner"))).unwrap();
    fs::create_dir_all(root.join("keep")).unwrap();
    write(&root.join(rel("skip\\inner\\hidden.txt")), 1);
    write(&root.join(rel("keep\\seen.txt")), 1);
    let index = index_for(&root);
    // Windows compares excluded folders without case.
    let config = Config {
        excluded: vec![root.join(if cfg!(windows) { "SKIP" } else { "skip" })],
        ..config
    };
    let _ix = start(&index, &root, config);
    let names = |index: &Index| -> Vec<String> {
        from_index(index, &root).into_iter().map(|e| e.0).collect()
    };
    assert_eq!(names(&index), ["keep", "keep\\seen.txt"]);

    write(&root.join(rel("skip\\more.txt")), 1);
    write(&root.join(rel("keep\\more.txt")), 1);
    let until = Instant::now() + Duration::from_secs(15);
    while names(&index).len() < 3 && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(names(&index), ["keep", "keep\\more.txt", "keep\\seen.txt"]);

    fs::rename(
        root.join(rel("keep\\seen.txt")),
        root.join(rel("skip\\seen.txt")),
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    while names(&index).len() > 2 && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(names(&index), ["keep", "keep\\more.txt"]);
}

/// The excluded folder is a place: once the folder around it has another
/// name, what is in it is listed.
#[test]
fn an_excluded_folder_moved_with_the_one_around_it_is_listed() {
    let root = test_dir("fsg-excluded-moved").join("drive");
    fs::create_dir_all(root.join(rel("a\\skip"))).unwrap();
    write(&root.join(rel("a\\skip\\hidden.txt")), 1);
    let index = index_for(&root);
    let config = Config {
        excluded: vec![root.join(rel("a\\skip"))],
        ..tested()
    };
    let _ix = start(&index, &root, config);
    let become_ = |wanted: &[&str]| {
        let names = || -> Vec<String> {
            let all = from_index(&index, &root).into_iter();
            all.map(|e| e.0).collect()
        };
        let until = Instant::now() + Duration::from_secs(15);
        while names() != wanted && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(names(), wanted);
    };
    become_(&["a"]);
    fs::rename(root.join("a"), root.join("b")).unwrap();
    become_(&["b", "b\\skip", "b\\skip\\hidden.txt"]);
    fs::rename(root.join("b"), root.join("a")).unwrap();
    become_(&["a"]);
}

/// The places on Linux' list, with the test's folder as the top of the
/// system's drive.
#[cfg(target_os = "linux")]
#[test]
fn listed_places_are_left_out_wherever_files_move() {
    let root = test_dir("fsg-ignored-places").join("drive");
    for folder in ["home/a/.cache/x", "tmp"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    for file in ["home/a/.cache/x/page", "home/a/notes", "tmp/y"] {
        write(&root.join(file), 1);
    }
    let index = index_for(&root);
    let config = Config {
        ignored: index_store::ignore::Ignored::new(&root, &root),
        ..tested()
    };
    let _ix = start(&index, &root, config);
    let become_ = |wanted: &[&str]| {
        let names = || -> Vec<String> {
            let all = from_index(&index, &root).into_iter();
            all.map(|e| e.0).collect()
        };
        let until = Instant::now() + Duration::from_secs(15);
        while names() != wanted && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(names(), wanted);
    };
    become_(&["home", "home\\a", "home\\a\\notes"]);
    write(&root.join("tmp/new"), 1);
    fs::rename(root.join("home/a/notes"), root.join("tmp/notes")).unwrap();
    fs::rename(root.join("home/a/.cache"), root.join("home/a/kept")).unwrap();
    become_(&[
        "home",
        "home\\a",
        "home\\a\\kept",
        "home\\a\\kept\\x",
        "home\\a\\kept\\x\\page",
    ]);
    fs::rename(root.join("home/a/kept"), root.join("home/a/.cache")).unwrap();
    become_(&["home", "home\\a"]);
}

/// What is on the list of temporary and system files is left out, in the
/// first scan and when it comes, goes or changes its place later.
#[cfg(windows)]
#[test]
fn listed_files_are_left_out_wherever_they_move() {
    let root = test_dir("fsg-ignored").join("drive");
    for folder in [
        r"code\.git\objects",
        r"code\node_modules\x",
        r"$Recycle.Bin",
    ] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    write(&root.join(r"code\.git\HEAD"), 1);
    write(&root.join(r"code\main.js"), 1);
    write(&root.join(r"code\node_modules\x\index.js"), 1);
    let index = index_for(&root);
    let config = Config {
        ignored: index_store::ignore::Ignored::new(&root, Path::new(r"C:\")),
        ..tested()
    };
    let _ix = start(&index, &root, config);
    let names = || -> Vec<String> {
        let all = from_index(&index, &root).into_iter();
        all.map(|e| e.0).collect()
    };
    let become_ = |wanted: &[&str]| {
        let until = Instant::now() + Duration::from_secs(15);
        while names() != wanted && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(names(), wanted);
    };
    become_(&["code", r"code\.git", r"code\main.js"]);
    // New ones, and one moved in.
    write(&root.join(r"code\.git\index"), 1);
    write(&root.join(r"code\node_modules\new.js"), 1);
    fs::rename(
        root.join(r"code\main.js"),
        root.join(r"code\.git\objects\main.js"),
    )
    .unwrap();
    write(&root.join("last.txt"), 1);
    become_(&["code", r"code\.git", "last.txt"]);
    // Moved out: a listed folder, and a closed one under another name.
    fs::rename(root.join(r"code\node_modules"), root.join("mods")).unwrap();
    fs::rename(root.join(r"code\.git"), root.join("git")).unwrap();
    let out = [
        "code",
        "git",
        r"git\HEAD",
        r"git\index",
        r"git\objects",
        r"git\objects\main.js",
        "last.txt",
        "mods",
        r"mods\new.js",
        r"mods\x",
        r"mods\x\index.js",
    ];
    become_(&out);
    // And back.
    fs::rename(root.join("mods"), root.join(r"code\node_modules")).unwrap();
    fs::rename(root.join("git"), root.join(r"code\.git")).unwrap();
    become_(&["code", r"code\.git", "last.txt"]);
}

#[cfg(windows)]
#[test]
fn links_are_listed_but_not_followed() {
    let base = test_dir("fsg-links");
    let root = base.join("drive");
    fs::create_dir_all(root.join("real")).unwrap();
    write(&root.join(rel("real\\file.txt")), 1);
    // A junction back up to the top: a loop if it were followed. Junctions
    // need no special right, unlike symbolic links.
    let made = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(root.join(rel("real\\loop")))
        .arg(&root)
        .output()
        .unwrap();
    assert!(made.status.success(), "junction not made: {made:?}");
    let index = index_for(&root);
    let _ix = start(&index, &root, Config::default());
    let names: Vec<String> = from_index(&index, &root).into_iter().map(|e| e.0).collect();
    assert_eq!(names, ["real", "real\\file.txt", "real\\loop"]);
}

#[cfg(unix)]
#[test]
fn links_are_listed_but_not_followed() {
    links("fsg-links", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn links_are_listed_but_not_followed_with_inotify() {
    links("fsg-links-ino", with_inotify());
}

#[cfg(unix)]
fn links(dir: &str, config: Config) {
    let root = test_dir(dir).join("drive");
    fs::create_dir_all(root.join("real")).unwrap();
    write(&root.join(rel("real\\file.txt")), 1);
    // A link back up to the top: a loop if it were followed.
    std::os::unix::fs::symlink(&root, root.join(rel("real\\loop"))).unwrap();
    let index = index_for(&root);
    let _ix = start(&index, &root, config);
    let names: Vec<String> = from_index(&index, &root).into_iter().map(|e| e.0).collect();
    assert_eq!(names, ["real", "real\\file.txt", "real\\loop"]);
}

/// Linux: a folder that cannot be read is skipped and counted, everything
/// else is listed, and once it can be read again its contents are listed
/// and followed, and it is no longer counted. A folder still unreadable
/// after a rename stays counted, and a new folder at its old path is not
/// taken for it.
#[cfg(unix)]
#[test]
fn unreadable_folders_are_skipped_and_counted() {
    unreadable("fsg-unreadable", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn unreadable_folders_are_skipped_and_counted_with_inotify() {
    unreadable("fsg-unreadable-ino", with_inotify());
}

#[cfg(unix)]
fn unreadable(dir: &str, config: Config) {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering::Relaxed;

    /// Gives the folders their rights back, also when the test fails, so
    /// the next run can clear them.
    struct Unlock(Vec<PathBuf>);
    impl Drop for Unlock {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
            }
        }
    }
    let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();

    let root = test_dir(dir).join("drive");
    fs::create_dir_all(root.join(rel("locked\\inner"))).unwrap();
    write(&root.join(rel("locked\\inner\\a.txt")), 1);
    write(&root.join(rel("locked\\b.txt")), 1);
    write(&root.join("open.txt"), 1);
    fs::create_dir_all(root.join(rel("A\\X"))).unwrap();
    write(&root.join(rel("A\\X\\c.txt")), 1);
    let _unlock = Unlock(vec![
        root.join("locked"),
        root.join(rel("A\\X")),
        root.join(rel("B\\X")),
    ]);
    mode(&root.join("locked"), 0o000);
    mode(&root.join(rel("A\\X")), 0o000);
    assert!(
        fs::read_dir(root.join("locked")).is_err(),
        "the folder can still be read (tests run as root?)"
    );

    let index = index_for(&root);
    let ix = start(&index, &root, config);
    let skipped = |n: u64, what: &str| {
        let until = Instant::now() + Duration::from_secs(15);
        while ix.stats().skipped.load(Relaxed) != n && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(ix.stats().skipped.load(Relaxed), n, "{what}");
    };
    settles(&index, &root, "first scan");
    assert_eq!(from_index(&index, &root).len(), 4);
    skipped(2, "first scan");

    write(&root.join("later.txt"), 1);
    settles(&index, &root, "file added beside them");

    mode(&root.join("locked"), 0o755);
    settles(&index, &root, "folder readable again");
    skipped(1, "folder readable again");
    write(&root.join(rel("locked\\inner\\new.txt")), 2);
    settles(&index, &root, "file added inside the folder readable again");

    fs::rename(root.join("A"), root.join("B")).unwrap();
    settles(
        &index,
        &root,
        "folder renamed with an unreadable one inside",
    );
    fs::create_dir_all(root.join(rel("A\\X"))).unwrap();
    write(&root.join(rel("A\\X\\d.txt")), 1);
    settles(&index, &root, "new folder at the unreadable one's old path");
    // Its rights changed once it is watched: not taken for the old one.
    mode(&root.join(rel("A\\X")), 0o700);
    thread::sleep(Duration::from_millis(500));
    settles(&index, &root, "rights of the new folder changed");
    skipped(1, "the renamed folder is still unreadable");

    mode(&root.join(rel("B\\X")), 0o755);
    settles(&index, &root, "renamed folder readable again");
    skipped(0, "renamed folder readable again");
    assert!(ix.is_running());
    assert_eq!(ix.stats().failure(), None);
}

/// Linux, with the limits of fanotify and inotify lowered for this test
/// only, in the VM: room for 40 more fanotify marks
/// and 80 more inotify watches of this account, and at most 16 queued
/// reports for each. Too many reports at once: they are lost and a fresh
/// scan follows, with either. More folders than both limits allow:
/// fanotify marks first, then inotify watches, and the whole tree is
/// indexed anyway; the folders past both are counted as unwatched and
/// listed again every round, so their changes appear too; changes in
/// watched folders appear at once.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs the watch limits lowered, done for this test in the Linux VM"]
fn watch_limits() {
    use std::sync::atomic::Ordering::Relaxed;
    let limit = |name: &str| -> u64 {
        fs::read_to_string(format!("/proc/sys/fs/{name}"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    // The limits count every watch of this account, also those of its
    // processes this test cannot look into (such as its systemd), so the
    // room left is set by the script that runs this test, as root.
    let limits = [
        limit("inotify/max_user_watches"),
        limit("fanotify/max_user_marks"),
        limit("inotify/max_queued_events"),
        limit("fanotify/max_queued_events"),
    ];
    assert!(
        limits[0] <= 1_000 && limits[1] <= 1_000 && limits[2] <= 32 && limits[3] <= 32,
        "limits not lowered: {limits:?}"
    );

    for (way, dir) in [
        (WatchWay::FolderMarks, "fsg-queue-fan"),
        (WatchWay::Inotify, "fsg-queue-ino"),
    ] {
        let root = test_dir(dir).join("drive");
        fs::create_dir_all(&root).unwrap();
        let index = index_for(&root);
        let config = Config {
            watch_way: Some(way),
            ..Config::default()
        };
        let ix = start(&index, &root, config);
        for i in 0..500 {
            write(&root.join(format!("f{i:04}.txt")), 1);
        }
        // Made while reports are lost: followed all the same afterwards.
        fs::create_dir_all(root.join("late").join("inner")).unwrap();
        fs::rename(root.join("late"), root.join("later")).unwrap();
        settles(&index, &root, "after lost reports");
        assert!(
            ix.stats().scans.load(Relaxed) >= 2,
            "{way:?}: no fresh scan was made"
        );
        write(&root.join("later").join("inner").join("x.txt"), 1);
        settles(
            &index,
            &root,
            "a file in a folder made while reports were lost",
        );
    }

    /// Gives the folders their rights back, also when the test fails.
    struct Unlock(Vec<PathBuf>);
    impl Drop for Unlock {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            for p in &self.0 {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
            }
        }
    }
    let root = test_dir("fsg-watches").join("drive");
    // Over the room the script leaves (120), whatever this test holds.
    let folders = 200;
    let mut locked = Unlock(Vec::new());
    for i in 0..folders {
        let dir = root.join(format!("d{i:04}"));
        fs::create_dir_all(dir.join("locked")).unwrap();
        write(&dir.join("a.txt"), 1);
        locked.0.push(dir.join("locked"));
    }
    // A folder that cannot be read in each: counted once, also in the
    // folders listed again every round.
    for p in &locked.0 {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let index = index_for(&root);
    let config = Config {
        relist_every: Duration::from_secs(2),
        ..Config::default()
    };
    let before = own_watches();
    let ix = start(&index, &root, config);
    settles(&index, &root, "whole tree past the watch limits");
    let after = own_watches();
    let (marks, watches) = (after.0 - before.0, after.1 - before.1);
    let unwatched = ix.stats().unwatched.load(Relaxed);
    println!("{folders} folders: {marks} marked, {watches} watched, {unwatched} unwatched");
    assert!(marks > 0 && watches > 0, "fanotify, then inotify");
    assert!(unwatched >= 50, "{unwatched} unwatched");
    assert_eq!(
        marks + watches + unwatched,
        folders + 1,
        "the top folder included"
    );

    let written = Instant::now();
    write(&root.join("top.txt"), 1);
    while !from_index(&index, &root).iter().any(|e| e.0 == "top.txt") {
        assert!(
            written.elapsed() < Duration::from_secs(1),
            "a change in a watched folder took over 1 s"
        );
        thread::sleep(Duration::from_millis(20));
    }
    for i in 0..folders {
        write(&root.join(format!("d{i:04}")).join("b.txt"), 1);
    }
    settles(&index, &root, "a file added in every folder");
    assert_eq!(ix.stats().skipped.load(Relaxed), folders, "after rounds");
    thread::sleep(Duration::from_secs(5));
    assert_eq!(
        ix.stats().skipped.load(Relaxed),
        folders,
        "after more rounds"
    );
    assert!(ix.is_running());
    assert_eq!(ix.stats().failure(), None);
}

/// fanotify marks and inotify watches held by this test's process.
#[cfg(target_os = "linux")]
fn own_watches() -> (u64, u64) {
    let (mut marks, mut watches) = (0, 0);
    for fd in fs::read_dir("/proc/self/fdinfo").unwrap().flatten() {
        if let Ok(info) = fs::read_to_string(fd.path()) {
            for l in info.lines() {
                marks += u64::from(l.starts_with("fanotify ino:"));
                watches += u64::from(l.starts_with("inotify wd:"));
            }
        }
    }
    (marks, watches)
}

/// A folder with 1,000 folders below it moved: every path is right
/// afterwards, and changes deep inside are followed at their new paths.
#[test]
fn a_large_folder_moved() {
    large_folder_moved("fsg-large-move", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn a_large_folder_moved_with_inotify() {
    large_folder_moved("fsg-large-move-ino", with_inotify());
}

fn large_folder_moved(dir: &str, config: Config) {
    let root = test_dir(dir).join("drive");
    for i in 0..1_000 {
        let d = root
            .join("big")
            .join(format!("g{:02}", i / 100))
            .join(format!("d{i:04}"));
        fs::create_dir_all(&d).unwrap();
        write(&d.join("a.txt"), 1);
    }
    fs::create_dir_all(root.join("other")).unwrap();
    let index = index_for(&root);
    let ix = start(&index, &root, config);

    // Windows refuses to move a folder while any file inside it is open,
    // and other programs (such as the virus scanner) read new files: tried
    // again for up to 5 s.
    let moved = Instant::now();
    while let Err(e) = fs::rename(root.join("big"), root.join("other").join("big2")) {
        assert!(
            cfg!(windows)
                && e.kind() == std::io::ErrorKind::PermissionDenied
                && moved.elapsed() < Duration::from_secs(5),
            "{e}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    settles(&index, &root, "large folder moved");
    let deep = root.join("other").join("big2").join("g05").join("d0555");
    write(&deep.join("new.txt"), 2);
    fs::create_dir(deep.join("newer")).unwrap();
    write(&deep.join("newer").join("x.txt"), 3);
    settles(&index, &root, "changes deep inside the moved folder");
    assert!(ix.is_running());
    assert_eq!(ix.stats().failure(), None);
}

/// A name added, removed and added again, as a file and as a folder,
/// faster than the reports are read: fanotify may combine the reports of
/// one name into one, without their order. The index must match the
/// folder afterwards.
#[test]
fn a_name_made_and_removed_quickly() {
    made_and_removed("fsg-quick-names", tested());
}

#[cfg(target_os = "linux")]
#[test]
fn a_name_made_and_removed_quickly_with_inotify() {
    made_and_removed("fsg-quick-names-ino", with_inotify());
}

fn made_and_removed(dir: &str, config: Config) {
    let root = test_dir(dir).join("drive");
    fs::create_dir_all(&root).unwrap();
    let index = index_for(&root);
    let _ix = start(&index, &root, config);
    for round in 0..20 {
        let (file, folder) = (root.join("f"), root.join("d"));
        write(&file, 1);
        fs::remove_file(&file).unwrap();
        if round % 2 == 0 {
            write(&file, 2);
        }
        fs::create_dir(&folder).unwrap();
        write(&folder.join("in.txt"), 1);
        fs::remove_dir_all(&folder).unwrap();
        if round % 2 == 0 {
            fs::create_dir(&folder).unwrap();
            write(&folder.join("again.txt"), 1);
        }
        settles(&index, &root, &format!("round {round}"));
        if round % 2 == 0 {
            fs::remove_file(&file).unwrap();
            fs::remove_dir_all(&folder).unwrap();
        }
    }
    settles(&index, &root, "all removed");
}

#[test]
fn old_entries_stay_until_the_new_scan_is_in() {
    let base = test_dir("fsg-restart");
    let root = base.join("drive");
    fs::create_dir_all(&root).unwrap();
    write(&root.join("before.txt"), 1);
    let index = index_for(&root);
    let ix = start(&index, &root, Config::default());
    drop(ix);
    mark_offline(&index, V);
    assert!(matches!(index.state(V), Some(VolumeState::Offline { .. })));
    // While away, the drive changed.
    fs::remove_file(root.join("before.txt")).unwrap();
    write(&root.join("after.txt"), 1);
    assert_eq!(from_index(&index, &root)[0].0, "before.txt");
    // An offline volume is not scanned.
    let refused = Indexer::start(index.clone(), V, root.clone(), Config::default()).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while refused.is_running() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !refused.is_running(),
        "indexer kept running on an offline volume"
    );
    assert!(refused.stats().failure().is_some());
    drop(refused);
    assert!(matches!(index.state(V), Some(VolumeState::Offline { .. })));
    assert_eq!(from_index(&index, &root)[0].0, "before.txt");
    // The drive is back: whoever starts the indexer marks it first.
    index.set_state(V, VolumeState::Updating);
    let _ix = start(&index, &root, Config::default());
    assert_eq!(index.state(V), Some(VolumeState::Online));
    settles(&index, &root, "drive back");
}

#[test]
fn an_unknown_volume_is_refused() {
    let root = test_dir("fsg-unknown");
    let index = Arc::new(Index::new());
    assert!(Indexer::start(index, V, root, Config::default()).is_err());
}

/// Whether something holds `dir` open: opening a folder with no sharing
/// fails while any other handle to it is open.
#[cfg(windows)]
fn held_open(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_LIST_DIRECTORY: u32 = 1;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .is_err()
}

/// `held_open` until it is not, for at most 5 s: other programs (virus
/// scanning) may look into the folder for a moment.
#[cfg(windows)]
fn let_go(dir: &Path) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while held_open(dir) {
        if Instant::now() > until {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Windows' notices about removing the drive, given to the indexer as
/// Windows gives them. Asked to remove it, the indexer stops and holds
/// nothing of the drive before it answers yes (its own notice handle
/// included); the entries stay. Refused (another program holds the drive):
/// the indexer the service starts again watches and scans. Removed without
/// asking (pulled out), or locked by a disk check or a format: let go as
/// well.
#[cfg(windows)]
#[test]
fn a_drive_asked_to_be_removed_is_let_go() {
    let root = test_dir("fsg-removal").join("drive");
    fs::create_dir_all(root.join("docs")).unwrap();
    write(&root.join(rel("docs\\a.txt")), 1);
    let index = index_for(&root);
    let ix = start(&index, &root, Config::default());
    assert!(held_open(&root), "the indexer holds the drive open");
    assert_eq!(ix.notices_hold_drive(), Some(true));

    assert_eq!(ix.device_notice(DeviceNotice::RemovalAsked), Some(true));
    assert!(!ix.is_running());
    assert!(let_go(&root), "something of the drive is still held");
    assert_eq!(ix.notices_hold_drive(), Some(false));
    assert_eq!(ix.stats().failure().as_deref(), Some(REMOVAL));
    assert_eq!(index.len(), 2);
    assert_eq!(ix.device_notice(DeviceNotice::RemovalRefused), Some(true));
    drop(ix);

    write(&root.join("later.txt"), 1);
    let ix = start(&index, &root, Config::default());
    settles(&index, &root, "scanned again after a refused removal");
    write(&root.join(rel("docs\\b.txt")), 1);
    settles(&index, &root, "watched again after a refused removal");

    assert_eq!(ix.device_notice(DeviceNotice::Removed), Some(true));
    assert!(!ix.is_running());
    assert!(let_go(&root), "something of the drive is still held");
    assert_eq!(ix.notices_hold_drive(), Some(false));
    drop(ix);

    let ix = start(&index, &root, Config::default());
    assert_eq!(ix.device_notice(DeviceNotice::Locked), Some(true));
    assert!(!ix.is_running());
    assert!(let_go(&root), "something of the drive is still held");
    assert_eq!(ix.notices_hold_drive(), Some(false));
    assert_eq!(ix.stats().failure().as_deref(), Some(REMOVAL));
}

/// Asked to remove the drive while the first scan runs: the scan stops
/// too, so it does not go on to the end. The tree (60,000 files) is made
/// once and kept.
#[cfg(windows)]
#[test]
fn a_removal_during_a_scan_stops_the_scan() {
    let root = centersearch_tests::small().join("fsg-removal-scan");
    let done = root.join("complete");
    if !done.exists() {
        let _ = fs::remove_dir_all(&root);
        for d in 0..600 {
            let dir = root.join("tree").join(format!("d{d:03}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                fs::write(dir.join(format!("f{f:03}.txt")), b"").unwrap();
            }
        }
        fs::write(&done, b"").unwrap();
    }
    let root = root.join("tree");
    let total = 600 + 600 * 100;
    let index = index_for(&root);
    let ix = Indexer::start(index.clone(), V, root.clone(), Config::default()).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while ix.stats().found() == 0 {
        assert!(Instant::now() < until, "the scan never started");
        thread::yield_now();
    }
    assert_eq!(ix.device_notice(DeviceNotice::RemovalAsked), Some(true));
    let listed = ix.stats().keys_given();
    println!("listed {listed} of {total} before stopping");
    assert!(listed < total, "the scan went on to the end");
    assert!(index.is_empty());
    assert!(let_go(&root), "something of the drive is still held");
}

#[test]
fn drive_identity_and_cursor() {
    let root = test_dir("fsg-identity");
    let id = drive_id(&root).unwrap();
    assert!(id.size > 0);
    assert_eq!(drive_id(&root).unwrap(), id, "same drive, same identity");
    assert_eq!(DriveId::from_cursor(&id.to_cursor()), Some(id));
    assert_eq!(DriveId::from_cursor(b"something else"), None);
}

/// Scan time, time until a change shows, and lookup memory at 1 million
/// files on the large (HDD) test folder. Run in a release build:
///
///     cargo test --release --test fs_generic measure_1m -- --ignored --nocapture
///
/// The files are made once (1,000 folders of 1,000 empty files) and kept
/// for later runs.
#[test]
#[ignore = "measurement, run by hand"]
fn measure_1m() {
    let base = centersearch_tests::large().join("fsg-1m");
    let root = base.join("drive");
    let done = base.join("complete");
    if !done.exists() {
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        let start = Instant::now();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let root = root.clone();
                thread::spawn(move || {
                    for d in (t..1_000).step_by(8) {
                        let dir = root.join(format!("folder_{d:04}"));
                        fs::create_dir(&dir).unwrap();
                        for f in 0..999 {
                            fs::write(dir.join(format!("file_{d:04}_{f:04}.dat")), b"").unwrap();
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        fs::write(&done, b"").unwrap();
        println!("made 1,000,000 entries in {:?}", start.elapsed());
    }

    let index = index_for(&root);
    let start = Instant::now();
    let ix = Indexer::start(index.clone(), V, root.clone(), Config::default()).unwrap();
    assert!(ix.wait_ready(Duration::from_secs(3_600)));
    println!(
        "first scan: {} entries, scan {} ms, ready after {:?}",
        index.len(),
        ix.stats()
            .last_scan_ms
            .load(std::sync::atomic::Ordering::Relaxed),
        start.elapsed()
    );
    let with = index.memory_bytes();
    index.set_lookup(V, false);
    let without = index.memory_bytes();
    index.set_lookup(V, true);
    println!(
        "index memory {} MB; lookup {} bytes per entry",
        with / 1_000_000,
        (with - without) as f64 / index.len() as f64
    );

    let mut delays = Vec::new();
    for i in 0..10 {
        let name = format!("probe_{i}.txt");
        let path = root.join("folder_0500").join(&name);
        let start = Instant::now();
        fs::write(&path, b"x").unwrap();
        while index.find_path(V, &["folder_0500", &name]).is_none() {
            assert!(start.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(1));
        }
        delays.push(start.elapsed());
        fs::remove_file(&path).unwrap();
        while index.find_path(V, &["folder_0500", &name]).is_some() {
            thread::sleep(Duration::from_millis(1));
        }
    }
    delays.sort();
    println!(
        "new file visible after: fastest {:?}, middle {:?}, slowest {:?}",
        delays[0], delays[5], delays[9]
    );

    let start = Instant::now();
    fs::rename(root.join("folder_0001"), root.join("folder_renamed")).unwrap();
    while index
        .find_path(V, &["folder_renamed", "file_0001_0000.dat"])
        .is_none()
    {
        assert!(start.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(1));
    }
    println!(
        "folder of 1,000 renamed, visible after {:?}",
        start.elapsed()
    );
    fs::rename(root.join("folder_renamed"), root.join("folder_0001")).unwrap();
    thread::sleep(Duration::from_secs(2));
}

struct FakeDrives(Vec<Vec<DriveInfo>>);

impl DriveSource for FakeDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        if self.0.len() > 1 {
            self.0.remove(0)
        } else {
            self.0[0].clone()
        }
    }
}

fn drive(letter: char, serial: u64) -> DriveInfo {
    DriveInfo {
        root: PathBuf::from(format!("{letter}:\\")),
        id: DriveId {
            serial,
            size: 1 << 30,
        },
        file_system: "exFAT".into(),
        removable: true,
    }
}

#[test]
fn drives_arriving_and_leaving_are_noticed() {
    let mut m = DriveMonitor::new(FakeDrives(vec![
        vec![drive('F', 1)],
        vec![drive('F', 1), drive('G', 2)],
        vec![drive('G', 2)],
        // The same drive under another letter.
        vec![drive('H', 2)],
    ]));
    assert_eq!(m.poll(), [DriveEvent::Arrived(drive('F', 1))]);
    assert_eq!(m.poll(), [DriveEvent::Arrived(drive('G', 2))]);
    assert_eq!(m.poll(), [DriveEvent::Left(drive('F', 1))]);
    assert_eq!(
        m.poll(),
        [
            DriveEvent::Left(drive('G', 2)),
            DriveEvent::Arrived(drive('H', 2))
        ]
    );
    assert!(m.poll().is_empty());
    assert_eq!(m.known(), [drive('H', 2)]);
}

/// Names that differ only in case are one name (NTFS, FAT32, exFAT):
/// writing under other case reaches the same file, the lookup finds it in
/// any case, and case-only renames of files and folders are followed.
fn names_differing_in_case(root: &Path) {
    fs::create_dir_all(root.join("Docs")).unwrap();
    write(&root.join("Docs").join("Report.txt"), 1);
    let index = index_for(root);
    let _ix = start(&index, root, Config::default());

    write(&root.join("DOCS").join("REPORT.TXT"), 5);
    settles(&index, root, "same name written in other case");
    assert_eq!(
        from_index(&index, root),
        [
            ("Docs".to_string(), true, 0),
            ("Docs\\Report.txt".to_string(), false, 5)
        ]
    );
    assert!(index.find_path(V, &["docs", "REPORT.txt"]).is_some());

    fs::rename(
        root.join("Docs").join("Report.txt"),
        root.join("Docs").join("REPORT.txt"),
    )
    .unwrap();
    settles(&index, root, "case-only rename of a file");

    fs::rename(root.join("Docs"), root.join("docs")).unwrap();
    settles(&index, root, "case-only rename of a folder with contents");
    assert!(index.find_path(V, &["DOCS", "report.txt"]).is_some());

    fs::remove_file(root.join("DOCS").join("report.TXT")).unwrap();
    settles(&index, root, "removed under other case");
}

/// The index holds each entry's dates as the disk gives them, in whole
/// seconds, for the first scan and for changes; on the disk, date modified
/// comes in steps of `modified_step_ms` and date created in steps of
/// `created_step_ms`.
fn times_match_the_disk(root: &Path, modified_step_ms: u128, created_step_ms: u128) {
    fs::create_dir_all(root).unwrap();
    for i in 0..8 {
        write(&root.join(format!("before_{i}.txt")), 1);
        thread::sleep(Duration::from_millis(137));
    }
    let index = index_for(root);
    let _ix = start(&index, root, Config::default());
    for i in 0..8 {
        write(&root.join(format!("after_{i}.txt")), 1);
        thread::sleep(Duration::from_millis(137));
    }
    settles(&index, root, "files written after the scan");

    let mut req = SearchRequest::text("");
    req.end = 1_000;
    let rows = index.search(&req).rows;
    assert_eq!(rows.len(), 16);
    let since = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).unwrap();
    for r in rows {
        let md = fs::metadata(root.join(&r.name)).unwrap();
        let (m, c) = (since(md.modified().unwrap()), since(md.created().unwrap()));
        assert_eq!(
            r.modified,
            m.as_secs() as i64,
            "date modified of {}",
            r.name
        );
        assert_eq!(r.created, c.as_secs() as i64, "date created of {}", r.name);
        assert_eq!(
            m.as_millis() % modified_step_ms,
            0,
            "date modified of {} on the disk: {m:?}",
            r.name
        );
        assert_eq!(
            c.as_millis() % created_step_ms,
            0,
            "date created of {} on the disk: {c:?}",
            r.name
        );
    }
}

#[cfg(windows)]
#[test]
fn names_differing_only_in_case() {
    names_differing_in_case(&test_dir("fsg-case").join("drive"));
}

/// A change made as soon as the drive is indexed is followed, also when the
/// watch's thread comes to run late.
#[test]
fn a_change_right_after_the_start_is_followed() {
    let root = test_dir("fsg-late-watch").join("drive");
    fs::create_dir_all(&root).unwrap();
    write(&root.join("before.txt"), 1);
    let index = index_for(&root);
    let late = || -> Box<dyn std::any::Any> {
        if thread::current().name() == Some("fs-generic watch") {
            thread::sleep(Duration::from_secs(1));
        }
        Box::new(())
    };
    let config = Config {
        thread_hook: Some(ThreadHook(Arc::new(late))),
        ..Config::default()
    };
    let _ix = start(&index, &root, config);
    write(&root.join("before.txt"), 5);
    write(&root.join("after.txt"), 1);
    settles(&index, &root, "changed right after the start");
}

#[test]
fn times_are_the_disks() {
    times_match_the_disk(&test_dir("fsg-times").join("drive"), 1, 1);
}

/// Run in the Linux VM on a btrfs disk: subvolumes
/// inside the drive, one there from the start and one made later, are
/// listed and followed like folders.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "runs in the Linux VM, on a btrfs disk"]
fn btrfs_subvolumes_inside_are_followed() {
    let root = test_dir("fsg-subvolumes").join("drive");
    fs::create_dir_all(&root).unwrap();
    let subvolume = |name: &str| {
        let made = std::process::Command::new("/usr/bin/btrfs")
            .args(["subvolume", "create"])
            .arg(root.join(name))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    };
    subvolume("first");
    write(&root.join("first").join("before.txt"), 1);
    let index = index_for(&root);
    let _ix = start(&index, &root, Config::default());
    settles(&index, &root, "at the start");
    write(&root.join("first").join("after.txt"), 1);
    settles(&index, &root, "a file in a subvolume");
    subvolume("second");
    write(&root.join("second").join("new.txt"), 1);
    settles(&index, &root, "a subvolume made later");
    fs::rename(
        root.join("first").join("after.txt"),
        root.join("first").join("renamed.txt"),
    )
    .unwrap();
    fs::remove_file(root.join("second").join("new.txt")).unwrap();
    settles(&index, &root, "renamed and deleted in subvolumes");
}

/// Run as root in the Linux VM, on the FAT32 and exFAT
/// test disks too: one fanotify mark for the whole file system on the VM's
/// own disk (ext4) and on FAT32; exFAT does not allow one, and gets a mark
/// per folder.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "runs as root in the Linux VM"]
fn root_ways_by_file_system() {
    assert!(as_root(), "run as root");
    let cases = [
        (test_dir("fsg-ways-root"), WatchWay::FileSystem),
        (
            test_disks::on_test_disk("FAT32", "ways"),
            WatchWay::FileSystem,
        ),
        (
            test_disks::on_test_disk("exFAT", "ways"),
            WatchWay::FolderMarks,
        ),
    ];
    for (dir, expected) in cases {
        let root = dir.join("drive");
        fs::create_dir_all(root.join("a")).unwrap();
        let index = index_for(&root);
        let ix = start(&index, &root, Config::default());
        assert_eq!(ix.stats().watch_way(), Some(expected), "{}", root.display());
        write(&root.join("a").join("new.txt"), 1);
        settles(&index, &root, &format!("{}", root.display()));
    }
}

/// The FAT32 and exFAT test disks of the test VMs, set up and listed in
/// `testdisks.json` (Windows: two hot-pluggable disks; Linux: two disks
/// mounted for tester). Run in the
/// VMs, one test at a time, as they share the small disks:
///
///     fs_generic test_disks --ignored --test-threads=1
mod test_disks {
    use super::*;

    /// Where the VM's setup script lists the disks.
    #[cfg(windows)]
    const DISK_LIST: &str = r"C:\CenterSearch\testdisks.json";
    #[cfg(unix)]
    const DISK_LIST: &str = "/var/tmp/CenterSearch/testdisks.json";

    /// A fresh folder for one test on the FAT32 or exFAT test disk, found
    /// through the VM's list (on Windows by volume id, never by drive
    /// letter). Fails when the disk is not there.
    pub(super) fn on_test_disk(file_system: &str, name: &str) -> PathBuf {
        let list = PathBuf::from(DISK_LIST);
        let text = fs::read_to_string(&list).unwrap_or_else(|e| panic!("{}: {e}", list.display()));
        let volume = json_records(&text).into_iter().find_map(|record| {
            if json_text(record, "FileSystem")? == file_system {
                json_text(record, "VolumePath")
            } else {
                None
            }
        });
        let volume = PathBuf::from(
            volume.unwrap_or_else(|| panic!("no {file_system} disk in {}", list.display())),
        );
        assert!(
            volume.is_dir(),
            "the {file_system} test disk is not attached"
        );
        let dir = volume.join("CenterSearch-tests").join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The records (`{...}`) of PowerShell's JSON list; braces inside quoted
    /// text, as in `Volume{...}`, belong to the text.
    fn json_records(text: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let (mut quoted, mut escaped, mut start) = (false, false, None);
        for (i, c) in text.char_indices() {
            match c {
                _ if escaped => escaped = false,
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '{' if !quoted => start = Some(i + 1),
                '}' if !quoted => {
                    if let Some(s) = start.take() {
                        out.push(&text[s..i]);
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// The text value of `key` in one record of PowerShell's JSON.
    fn json_text(record: &str, key: &str) -> Option<String> {
        let rest = record.split(&format!("\"{key}\"")).nth(1)?;
        let rest = rest
            .trim_start()
            .strip_prefix(':')?
            .trim_start()
            .strip_prefix('"')?;
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        None
    }

    #[test]
    fn reading_the_test_disk_list() {
        let record = r#"
            "Label":  "CS_FAT32",
            "FileSystem":  "FAT32",
            "VolumePath":  "\\\\?\\Volume{0a1b2c3d-0000-0000-0000-100000000000}\\",
            "ImageFile":  "C:\\\\Disks\\fat32.vhdx\u0027"
        "#;
        assert_eq!(json_text(record, "FileSystem").as_deref(), Some("FAT32"));
        assert_eq!(
            json_text(record, "VolumePath").as_deref(),
            Some(r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\")
        );
        assert_eq!(
            json_text(record, "ImageFile").as_deref(),
            Some(r"C:\\Disks\fat32.vhdx'")
        );
        assert_eq!(json_text(record, "Missing"), None);
        assert_eq!(
            json_text(r#""Label": "a\tb\nc\"d""#, "Label").as_deref(),
            Some("a\tb\nc\"d")
        );
        let list = format!("[\r\n    {{{record}}},\r\n    {{\"FileSystem\": \"exFAT\"}}\r\n]");
        let records = json_records(&list);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0], record);
        assert_eq!(
            json_text(records[1], "FileSystem").as_deref(),
            Some("exFAT")
        );
    }

    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn fat32_changes_are_followed() {
        let dir = on_test_disk("FAT32", "fsg-changes");
        follow_changes(&dir.join("drive"), Config::default());
    }

    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn exfat_changes_are_followed() {
        let dir = on_test_disk("exFAT", "fsg-changes");
        follow_changes(&dir.join("drive"), Config::default());
    }

    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn fat32_names_differing_only_in_case() {
        let dir = on_test_disk("FAT32", "fsg-case");
        names_differing_in_case(&dir.join("drive"));
    }

    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn exfat_names_differing_only_in_case() {
        let dir = on_test_disk("exFAT", "fsg-case");
        names_differing_in_case(&dir.join("drive"));
    }

    /// FAT32: date modified in 2-second steps, date created in 10 ms steps.
    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn fat32_times() {
        let dir = on_test_disk("FAT32", "fsg-times");
        times_match_the_disk(&dir.join("drive"), 2_000, 10);
    }

    /// exFAT: date created in 10 ms steps; date modified in 2-second steps
    /// as Windows writes it, in 10 ms steps as Linux writes it.
    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn exfat_times() {
        let dir = on_test_disk("exFAT", "fsg-times");
        let modified_step_ms = if cfg!(windows) { 2_000 } else { 10 };
        times_match_the_disk(&dir.join("drive"), modified_step_ms, 10);
    }

    /// FAT32 files per folder: files with short names (one folder entry each)
    /// are made until the disk refuses; the figure is printed and the index
    /// lists them all.
    #[test]
    #[ignore = "runs in the test VMs, on their FAT32 and exFAT test disks"]
    fn fat32_files_per_folder_limit() {
        let dir = on_test_disk("FAT32", "fsg-limit");
        let root = dir.join("drive");
        let full = root.join("FULL");
        fs::create_dir_all(&full).unwrap();
        let started = Instant::now();
        let mut n = 0u64;
        let refusal = loop {
            match fs::write(full.join(format!("{n:08}.TXT")), b"") {
                Ok(()) => n += 1,
                Err(e) => break e,
            }
            assert!(n < 70_000, "no limit found");
        };
        println!(
            "FAT32 folder full after {n} files ({:?}): {refusal}",
            started.elapsed()
        );
        assert!((65_000..=65_535).contains(&n), "{n} files");

        let index = index_for(&root);
        let ix = Indexer::start(index.clone(), V, root.clone(), Config::default()).unwrap();
        assert!(ix.wait_ready(Duration::from_secs(300)));
        assert_eq!(index.len() as u64, n + 1);
        // A long name needs several folder entries: no room for it.
        assert!(fs::write(full.join("a name too long for 8.3.txt"), b"").is_err());
        fs::remove_file(full.join("00000000.TXT")).unwrap();
        let until = Instant::now() + Duration::from_secs(15);
        while index.len() as u64 != n && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(index.len() as u64, n);
    }
}

#[test]
fn names_in_any_alphabet_are_scanned_and_followed() {
    let base = test_dir("fsg-alphabets");
    let root = base.join("drive");
    fs::create_dir_all(&root).unwrap();
    let (before, after) = ALPHABETS.split_at(ALPHABETS.len() / 2);
    for (name, _) in before {
        write(&root.join(name), 1);
    }
    let index = index_for(&root);
    let _ix = start(&index, &root, Config::default());
    assert_eq!(from_index(&index, &root), from_disk(&root));
    for (name, _) in after {
        write(&root.join(name), 2);
    }
    // One name in both forms: two files, whether the second is new or
    // gets its name later.
    let (one, two) = (root.join("reçu.txt"), root.join("rec\u{327}u.txt"));
    write(&one, 3);
    settles(&index, &root, "new files");
    write(&two, 4);
    settles(&index, &root, "the other form");
    fs::rename(&two, root.join("x.txt")).unwrap();
    settles(&index, &root, "the other form renamed away");
    fs::rename(root.join("x.txt"), &two).unwrap();
    settles(&index, &root, "the other form back");
    assert_eq!(index.len(), ALPHABETS.len() + 2);
    for (name, part) in ALPHABETS {
        let found = index.search(&SearchRequest::text(part));
        assert!(found.rows.iter().any(|r| r.name == *name), "{part}");
    }
    fs::remove_file(&two).unwrap();
    settles(&index, &root, "one of the two removed");
    fs::rename(&one, root.join("Rec\u{327}u 2.txt")).unwrap();
    settles(&index, &root, "renamed to the other form");
    for (name, _) in ALPHABETS {
        fs::rename(root.join(name), root.join(format!("2 {name}"))).unwrap();
    }
    settles(&index, &root, "renamed");
    for (name, _) in ALPHABETS {
        fs::remove_file(root.join(format!("2 {name}"))).unwrap();
    }
    settles(&index, &root, "removed");
    assert_eq!(index.len(), 1);
}

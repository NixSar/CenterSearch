//! fs-ntfs: reading an NTFS drive's whole file table from its device and,
//! on Windows, following its change journal.
//!
//! Windows: on the test disk CS-NTFS in the Windows VM (found through the
//! VM's `testdisks.json`, by volume id), run as administrator. Linux: on
//! the test disk CS-NTFS-LINUX in the Linux VM, mounted by the test once
//! with ntfs3 and once with ntfs-3g, run as root. Each test fills a folder
//! on the disk, then the full read must list exactly what fs-generic's
//! scan of the same drive lists, with the same details. The change tests
//! (Windows) compare the index after every step with a fresh full read.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicU64;

use index_store::NewEntry;

/// What both readings must agree on for one path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Facts {
    is_dir: bool,
    size: u64,
    modified: i64,
    /// `None` where the system does not report it (Linux without a
    /// creation time).
    created: Option<i64>,
    /// `None` on Linux, where fs-generic gives a name's dot instead.
    flags: Option<(bool, bool)>,
}

/// Every entry by its path below the top folder (key `top`), with `/`
/// between the names.
fn by_path(entries: &[NewEntry], top: u64, flags: bool) -> BTreeMap<String, Facts> {
    let at: BTreeMap<u64, &NewEntry> = entries.iter().map(|e| (e.key, e)).collect();
    let path = |e: &NewEntry| -> Option<String> {
        let mut parts = vec![e.name.clone()];
        let mut parent = e.parent;
        while parent != top {
            let p = at.get(&parent)?;
            parts.push(p.name.clone());
            parent = p.parent;
        }
        parts.reverse();
        Some(parts.join("/"))
    };
    entries
        .iter()
        .map(|e| {
            let p = path(e).unwrap_or_else(|| panic!("{} has no way to the top", e.name));
            let facts = Facts {
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
                created: Some(e.created),
                flags: flags.then_some((e.hidden, e.system)),
            };
            (p, facts)
        })
        .collect()
}

/// Files and folders of each kind the full read must handle: many files,
/// nested folders, a renamed folder with its contents, removed files, an
/// empty file, a file too large to sit in its record, a hard link, names
/// outside ASCII.
fn fill(dir: &Path) {
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap();
    }
    fs::create_dir_all(dir.join("a").join("b")).unwrap();
    fs::create_dir_all(dir.join("c")).unwrap();
    for i in 0..300 {
        fs::write(dir.join("a").join(format!("file {i}.txt")), i.to_string()).unwrap();
    }
    for i in 0..50 {
        fs::write(dir.join("a").join("b").join(format!("deep {i}")), "x").unwrap();
    }
    fs::write(dir.join("c").join("empty"), "").unwrap();
    fs::write(dir.join("c").join("large.bin"), vec![7u8; 3 << 20]).unwrap();
    fs::write(dir.join("c").join("Ünïcødé ñame €.txt"), "u").unwrap();
    fs::hard_link(
        dir.join("c").join("Ünïcødé ñame €.txt"),
        dir.join("c").join("hard link.txt"),
    )
    .unwrap();
    fs::rename(dir.join("a"), dir.join("a renamed")).unwrap();
    for i in 0..100 {
        fs::remove_file(dir.join("a renamed").join(format!("file {i}.txt"))).unwrap();
    }
}

/// The full read and fs-generic's scan of the drive at `root`, by path.
/// Paths below folders fs-generic could not open are left out of both.
fn both(
    root: &Path,
    device: &fs_ntfs::device::Volume,
    flags: bool,
) -> (BTreeMap<String, Facts>, BTreeMap<String, Facts>) {
    let read = fs_ntfs::read::full_read(device, &[]).unwrap();
    assert_eq!(read.damaged, 0, "damaged records");
    let mut ntfs = by_path(&read.entries, fs_ntfs::record::ROOT, flags);
    let keys = AtomicU64::new(1);
    let scan = fs_generic::scan(root, fs_generic::ROOT_KEY, &keys, &[]);
    let mut generic = by_path(&scan.entries, fs_generic::ROOT_KEY, flags);
    let unread: Vec<String> = scan
        .unread
        .iter()
        .filter_map(|p| p.strip_prefix(root).ok())
        .map(|p| {
            let parts: Vec<String> = p
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            format!("{}/", parts.join("/"))
        })
        .collect();
    for map in [&mut ntfs, &mut generic] {
        map.retain(|p, _| !unread.iter().any(|u| p.starts_with(u.as_str())));
        if !flags {
            for f in map.values_mut() {
                f.flags = None;
            }
        }
    }
    (ntfs, generic)
}

/// Asserts the two listings agree, showing the first differences.
fn same(ntfs: &BTreeMap<String, Facts>, generic: &BTreeMap<String, Facts>, created: bool) {
    let mut wrong = Vec::new();
    for (p, g) in generic {
        match ntfs.get(p) {
            None => wrong.push(format!("missing from the full read: {p}")),
            Some(n) => {
                let mut n = n.clone();
                let mut g = g.clone();
                if !created || g.created == Some(0) {
                    n.created = None;
                    g.created = None;
                }
                if n != g {
                    wrong.push(format!("{p}: full read {n:?}, scan {g:?}"));
                }
            }
        }
    }
    for p in ntfs.keys().filter(|p| !generic.contains_key(*p)) {
        wrong.push(format!("only in the full read: {p}"));
    }
    assert!(
        wrong.is_empty(),
        "{} differences, first ones:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(20)].join("\n")
    );
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    use index_store::{Index, VolumeId, VolumeInfo, VolumeState};

    const DISK_LIST: &str = r"C:\CenterSearch\testdisks.json";

    /// The volume path (`\\?\Volume{...}\`) of the test disk labelled
    /// `label`, from the VM's list.
    fn test_disk(label: &str) -> PathBuf {
        let text = fs::read_to_string(DISK_LIST).unwrap_or_else(|e| panic!("{DISK_LIST}: {e}"));
        let volume = json_records(&text)
            .into_iter()
            .find_map(|r| (json_text(r, "Label")? == label).then(|| json_text(r, "VolumePath"))?)
            .unwrap_or_else(|| panic!("no {label} in {DISK_LIST}"));
        let volume = PathBuf::from(volume);
        assert!(
            volume.is_dir(),
            "{label} is not attached (after an eject, until the VM restarts)"
        );
        volume
    }

    /// The service reads CS-NTFS from its file table and follows its change
    /// journal, scans the FAT32 disk, finds a file made on each, and after
    /// a restart reads on from CS-NTFS's saved place.
    #[test]
    #[ignore = "needs the Windows VM's test disks and administrator rights"]
    fn a_service_reads_ntfs_drives_from_the_file_table() {
        use std::time::Duration;
        use with_service::{Run, found, online};

        let ntfs = PathBuf::from(format!(r"{}\", test_drive("CS-NTFS")));
        let fat = PathBuf::from(format!(r"{}\", test_drive("CS-FAT32")));
        let dir = ["CenterSearch-tests", "service"];
        for root in [&ntfs, &fat] {
            fs::create_dir_all(root.join(dir[0]).join(dir[1])).unwrap();
        }
        let run = Run::new("fsn-service", &[ntfs.clone(), fat.clone()]);
        let svc = run.start();
        online(&svc, 1, Duration::from_secs(60));
        online(&svc, 2, Duration::from_secs(60));
        let (first, second) = (ntfs.display(), fat.display());
        for line in [
            "read from the NTFS file table, changes from the change journal",
            "read in full (",
        ] {
            run.log_says(&format!("{first}: {line}"), Duration::from_secs(5));
        }
        let log = run.log();
        let other = format!("{second}: read from the NTFS");
        assert!(!log.contains(&other), "{log}");
        assert!(!log.contains("NTFS reader not used"), "{log}");
        for (v, root, name) in [(1, &ntfs, "on-ntfs.txt"), (2, &fat, "on-fat.txt")] {
            fs::write(root.join(dir[0]).join(dir[1]).join(name), b"1").unwrap();
            found(&svc, v, &[dir[0], dir[1], name]);
        }
        svc.stop();

        // Started again: read on from the saved place, and a file made
        // while stopped is there.
        fs::write(
            ntfs.join(dir[0]).join(dir[1]).join("while-stopped.txt"),
            b"1",
        )
        .unwrap();
        let before = run.log().len();
        let svc = run.start();
        online(&svc, 1, Duration::from_secs(60));
        let start = std::time::Instant::now();
        let read_on = format!("{first}: read on from the saved place");
        while !run.log()[before..].contains(&read_on) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "not read on from the saved place:\n{}",
                &run.log()[before..]
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        found(&svc, 1, &[dir[0], dir[1], "while-stopped.txt"]);
        svc.stop();
    }

    /// The drive letter (`G:`) of the test disk labelled `label`.
    fn test_drive(label: &str) -> String {
        let text = fs::read_to_string(DISK_LIST).unwrap();
        json_records(&text)
            .into_iter()
            .find_map(|r| (json_text(r, "Label")? == label).then(|| json_text(r, "Drive"))?)
            .unwrap_or_else(|| panic!("no {label} in {DISK_LIST}"))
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
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn full_read_lists_what_a_folder_scan_and_windows_list() {
        let root = test_disk("CS-NTFS");
        fill(&root.join("CenterSearch-tests").join("ntfs-read"));
        let device = fs_ntfs::device::open(&root).unwrap();
        let (ntfs, mut generic) = both(&root, &device, true);
        assert!(ntfs.len() > 250, "only {} entries", ntfs.len());
        // A folder scan gives each folder's times as its parent folder
        // lists them, which lag behind; the folder's own record has them.
        for (p, f) in generic.iter_mut().filter(|(_, f)| f.is_dir) {
            let modified = fs::metadata(root.join(p)).unwrap().modified().unwrap();
            f.modified = modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
        }
        same(&ntfs, &generic, true);

        // Windows' own listing of the file table: every file it lists
        // (one name each) is among the full read's names.
        let read = fs_ntfs::read::full_read(&device, &[]).unwrap();
        let names: std::collections::HashSet<(u64, u64, &str)> = read
            .entries
            .iter()
            .map(|e| (e.key & ((1 << 48) - 1), e.parent, e.name.as_str()))
            .collect();
        let records: std::collections::HashSet<u64> = names.iter().map(|&(r, _, _)| r).collect();
        let listed = fs_ntfs::device::usn_names(&device).unwrap();
        let mut checked = 0;
        for (file, parent, name) in &listed {
            if records.contains(file) {
                assert!(
                    names.contains(&(*file, *parent, name.as_str())),
                    "Windows lists {name} (record {file}, folder {parent}), the full read does not"
                );
                checked += 1;
            }
        }
        let listed_records: std::collections::HashSet<u64> =
            listed.iter().map(|&(f, _, _)| f).collect();
        let missing: Vec<&u64> = records.difference(&listed_records).collect();
        assert!(
            missing.is_empty(),
            "records Windows does not list: {missing:?}"
        );
        assert_eq!(checked, records.len());
    }

    use index_store::{SearchRequest, SortKey};
    use std::thread;
    use std::time::{Duration, Instant};

    const V: VolumeId = VolumeId(9);

    /// (path with `/`, folder, size, modified) for every entry.
    type Listing = Vec<(String, bool, u64, i64)>;

    fn index_for(root: &Path) -> Arc<Index> {
        let index = Arc::new(Index::new());
        index
            .add_volume(VolumeInfo {
                id: V,
                root: root.display().to_string(),
                separator: '\\',
                label: "CS-NTFS".into(),
                root_key: fs_ntfs::record::ROOT,
            })
            .unwrap();
        index
    }

    fn from_index(index: &Index, root: &Path) -> Listing {
        let mut req = SearchRequest::text("");
        req.sort = SortKey::Path;
        req.end = 1_000_000;
        let root = root.display().to_string();
        let mut out: Listing = index
            .search(&req)
            .rows
            .into_iter()
            .map(|r| {
                let folder = r.folder.strip_prefix(root.as_str()).unwrap_or(&r.folder);
                let folder = folder.trim_matches('\\').replace('\\', "/");
                let path = if folder.is_empty() {
                    r.name
                } else {
                    format!("{folder}/{}", r.name)
                };
                (path, r.is_dir, r.size, r.modified)
            })
            .collect();
        out.sort();
        out
    }

    fn from_full_read(root: &Path) -> Listing {
        let device = fs_ntfs::device::open(root).unwrap();
        let read = fs_ntfs::read::full_read(&device, &[]).unwrap();
        let mut out: Listing = by_path(&read.entries, fs_ntfs::record::ROOT, false)
            .into_iter()
            .map(|(p, f)| (p, f.is_dir, f.size, f.modified))
            .collect();
        out.sort();
        out
    }

    /// Waits until the index matches a fresh full read; fails with the
    /// differences.
    fn settles(index: &Index, ix: &fs_ntfs::Indexer, root: &Path, what: &str) {
        let start = Instant::now();
        loop {
            let (a, b) = (from_index(index, root), from_full_read(root));
            if a == b {
                return;
            }
            if start.elapsed() > Duration::from_secs(15) {
                let only_index: Vec<_> = a.iter().filter(|x| !b.contains(x)).take(20).collect();
                let only_read: Vec<_> = b.iter().filter(|x| !a.contains(x)).take(20).collect();
                panic!(
                    "{what}: index and full read differ (indexer: {:?}, {} batches, {} full reads, {} damaged)\nonly in the index: {only_index:#?}\nonly in the full read: {only_read:#?}",
                    ix.stats().failure(),
                    ix.stats()
                        .batches
                        .load(std::sync::atomic::Ordering::Relaxed),
                    ix.stats()
                        .full_reads
                        .load(std::sync::atomic::Ordering::Relaxed),
                    ix.stats()
                        .damaged
                        .load(std::sync::atomic::Ordering::Relaxed),
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn write(path: &Path, bytes: usize) {
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    /// A clean folder for one test on CS-NTFS, the drive's top folder, and
    /// an indexer following the drive.
    fn follow(
        dir: &str,
        excluded: Vec<PathBuf>,
    ) -> (PathBuf, PathBuf, Arc<Index>, fs_ntfs::Indexer) {
        let root = test_disk("CS-NTFS");
        let base = root.join("CenterSearch-tests").join(dir);
        if base.exists() {
            fs::remove_dir_all(&base).unwrap();
        }
        fs::create_dir_all(&base).unwrap();
        let index = index_for(&root);
        let config = fs_ntfs::Config {
            excluded,
            ..fs_ntfs::Config::default()
        };
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config).unwrap();
        assert!(
            ix.wait_ready(Duration::from_secs(60)),
            "no first read: {:?}",
            ix.stats().failure()
        );
        (root, base, index, ix)
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn changes_are_followed() {
        let (root, d, index, ix) = follow("ntfs-changes", Vec::new());
        fs::create_dir_all(d.join("docs")).unwrap();
        write(&d.join("docs").join("a.txt"), 1);
        settles(&index, &ix, &root, "folder with a file created");

        write(&d.join("new.txt"), 5);
        settles(&index, &ix, &root, "file created");

        write(&d.join("new.txt"), 5000);
        settles(&index, &ix, &root, "file grew");

        fs::create_dir_all(d.join("x").join("y").join("z")).unwrap();
        write(&d.join("x").join("y").join("z").join("inside.txt"), 3);
        write(&d.join("x").join("y").join("sibling.txt"), 4);
        settles(&index, &ix, &root, "folders with files created");

        fs::rename(d.join("new.txt"), d.join("renamed.txt")).unwrap();
        settles(&index, &ix, &root, "file renamed");

        fs::rename(d.join("renamed.txt"), d.join("RENAMED.txt")).unwrap();
        settles(&index, &ix, &root, "case of a file name changed");

        fs::rename(d.join("x"), d.join("X2")).unwrap();
        settles(&index, &ix, &root, "folder with contents renamed");

        fs::rename(d.join("X2"), d.join("docs").join("moved")).unwrap();
        settles(
            &index,
            &ix,
            &root,
            "folder with contents moved into another",
        );

        fs::rename(
            d.join("docs").join("a.txt"),
            d.join("docs").join("moved").join("y").join("a.txt"),
        )
        .unwrap();
        settles(&index, &ix, &root, "file moved deeper");

        fs::hard_link(d.join("RENAMED.txt"), d.join("docs").join("link.txt")).unwrap();
        settles(&index, &ix, &root, "hard link added");

        fs::remove_file(d.join("RENAMED.txt")).unwrap();
        settles(
            &index,
            &ix,
            &root,
            "first name of a hard-linked file removed",
        );

        fs::remove_file(d.join("docs").join("link.txt")).unwrap();
        settles(&index, &ix, &root, "last name removed");

        fs::remove_dir_all(d.join("docs")).unwrap();
        settles(&index, &ix, &root, "folder tree removed");

        fs::create_dir(d.join("again")).unwrap();
        write(&d.join("again").join("1.txt"), 1);
        fs::remove_dir_all(d.join("again")).unwrap();
        fs::create_dir(d.join("again")).unwrap();
        write(&d.join("again").join("2.txt"), 2);
        settles(&index, &ix, &root, "folder removed and created again");

        assert!(ix.is_running());
        assert_eq!(ix.stats().failure(), None);
        assert_eq!(
            ix.stats()
                .full_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn quick_steps_in_one_batch() {
        let (root, d, index, ix) = follow("ntfs-batch", Vec::new());
        // One batch catches everything: a long wait after the first change.
        drop(ix);
        let config = fs_ntfs::Config {
            batch_wait: Duration::from_millis(500),
            ..fs_ntfs::Config::default()
        };
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config).unwrap();
        assert!(ix.wait_ready(Duration::from_secs(60)));
        fs::create_dir_all(d.join("A").join("inner")).unwrap();
        fs::create_dir_all(d.join("B")).unwrap();
        fs::create_dir_all(d.join("D")).unwrap();
        for f in ["f.txt", "a.txt"] {
            write(&d.join(f), 1);
        }
        write(&d.join("A").join("x.txt"), 1);
        write(&d.join("A").join("inner").join("deep.txt"), 1);
        write(&d.join("B").join("x.txt"), 1);
        write(&d.join("D").join("c.txt"), 1);
        settles(&index, &ix, &root, "start");

        // Save by backup: rename, write anew, delete the backup.
        fs::rename(d.join("f.txt"), d.join("f.txt~")).unwrap();
        write(&d.join("f.txt"), 2);
        fs::remove_file(d.join("f.txt~")).unwrap();
        settles(&index, &ix, &root, "save by backup");

        fs::rename(d.join("a.txt"), d.join("b.txt")).unwrap();
        fs::remove_file(d.join("b.txt")).unwrap();
        settles(&index, &ix, &root, "rename then delete");

        fs::rename(d.join("A"), d.join("Z")).unwrap();
        fs::rename(d.join("Z"), d.join("A")).unwrap();
        settles(&index, &ix, &root, "rename and back");

        fs::rename(d.join("D").join("c.txt"), d.join("c.txt")).unwrap();
        fs::remove_dir(d.join("D")).unwrap();
        settles(&index, &ix, &root, "move out then remove folder");

        fs::remove_file(d.join("B").join("x.txt")).unwrap();
        fs::remove_dir(d.join("B")).unwrap();
        fs::rename(d.join("A"), d.join("B")).unwrap();
        write(&d.join("B").join("x.txt"), 3);
        settles(&index, &ix, &root, "move into a deleted folder's place");

        fs::create_dir(d.join("N")).unwrap();
        write(&d.join("N").join("1.txt"), 1);
        fs::remove_file(d.join("N").join("1.txt")).unwrap();
        fs::remove_dir(d.join("N")).unwrap();
        fs::create_dir(d.join("N")).unwrap();
        write(&d.join("N").join("2.txt"), 1);
        settles(&index, &ix, &root, "made, deleted, made again");

        // Many files at once.
        fs::create_dir(d.join("many")).unwrap();
        for i in 0..2000 {
            write(&d.join("many").join(format!("{i}.txt")), i % 7);
        }
        fs::rename(d.join("many"), d.join("B").join("many")).unwrap();
        settles(&index, &ix, &root, "2000 files made and their folder moved");
        assert_eq!(ix.stats().failure(), None);
    }

    /// Folders moved in and out of the listed part of the drive (into and
    /// out of an excluded folder) and copied in from and out to another
    /// drive.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn excluded_folders_and_moves_in_and_out() {
        let root = test_disk("CS-NTFS");
        let skip = root
            .join("CenterSearch-tests")
            .join("ntfs-moves")
            .join("skip");
        let (root, d, index, ix) = follow("ntfs-moves", vec![skip.clone()]);
        fs::create_dir_all(&skip).unwrap();
        fs::create_dir_all(d.join("tree").join("sub")).unwrap();
        write(&d.join("tree").join("sub").join("f.txt"), 9);
        write(&skip.join("hidden.txt"), 1);
        let listed = |path: &str| {
            from_index(&index, &root)
                .iter()
                .any(|e| e.0.ends_with(path))
        };
        let start = Instant::now();
        while !listed("ntfs-moves/tree/sub/f.txt") && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(listed("ntfs-moves/tree/sub/f.txt"));
        assert!(!listed("ntfs-moves/skip"));

        fs::rename(d.join("tree"), skip.join("tree")).unwrap();
        thread::sleep(Duration::from_secs(1));
        assert!(!listed("ntfs-moves/tree"), "moved into the excluded folder");
        assert!(!listed("tree/sub/f.txt"));

        fs::rename(skip.join("tree"), d.join("back")).unwrap();
        let start = Instant::now();
        while !listed("ntfs-moves/back/sub/f.txt") && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            listed("ntfs-moves/back/sub/f.txt"),
            "moved out of the excluded folder"
        );

        // In from and out to the system drive.
        let outside = std::env::temp_dir().join("cs-ntfs-outside");
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(outside.join("o")).unwrap();
        write(&outside.join("o").join("1.txt"), 4);
        fs::create_dir(d.join("o")).unwrap();
        fs::copy(outside.join("o").join("1.txt"), d.join("o").join("1.txt")).unwrap();
        fs::remove_dir_all(&outside).unwrap();
        let start = Instant::now();
        while !listed("ntfs-moves/o/1.txt") && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(listed("ntfs-moves/o/1.txt"), "copied in");
        fs::remove_dir_all(d.join("back")).unwrap();
        let start = Instant::now();
        while listed("ntfs-moves/back") && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(!listed("ntfs-moves/back"), "removed");
        assert_eq!(ix.stats().failure(), None);
    }

    /// The files of a folder that gets a name on the list of system files
    /// leave the index, and come back with its old name.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn listed_files_go_and_come_with_the_name_of_their_folder() {
        let root = test_disk("CS-NTFS");
        let d = root.join(r"CenterSearch-tests\ntfs-ignored");
        let _ = fs::remove_dir_all(&d);
        for folder in [r"code\.git\objects", r"code\node_modules"] {
            fs::create_dir_all(d.join(folder)).unwrap();
            write(&d.join(folder).join("x.js"), 1);
        }
        let index = index_for(&root);
        let config = fs_ntfs::Config {
            ignored: index_store::ignore::Ignored::new(&root, Path::new(r"C:\")),
            ..fs_ntfs::Config::default()
        };
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config).unwrap();
        assert!(ix.wait_ready(Duration::from_secs(60)));
        let become_ = |wanted: &[&str]| {
            let start = Instant::now();
            loop {
                let all = from_index(&index, &root).into_iter();
                let now: Vec<String> = all
                    .filter_map(|e| Some(e.0.split_once("ntfs-ignored/")?.1.to_owned()))
                    .collect();
                if now == wanted {
                    return;
                }
                assert!(start.elapsed() < Duration::from_secs(15), "{now:?}");
                thread::sleep(Duration::from_millis(100));
            }
        };
        become_(&["code", "code/.git"]);
        fs::rename(d.join(r"code\.git"), d.join(r"code\git")).unwrap();
        fs::rename(d.join(r"code\node_modules"), d.join("mods")).unwrap();
        let out = [
            "code",
            "code/git",
            "code/git/objects",
            "code/git/objects/x.js",
            "mods",
            "mods/x.js",
        ];
        become_(&out);
        fs::rename(d.join(r"code\git"), d.join(r"code\.git")).unwrap();
        fs::rename(d.join("mods"), d.join(r"code\node_modules")).unwrap();
        become_(&["code", "code/.git"]);
        assert_eq!(ix.stats().failure(), None);
    }

    /// An indexer following the folder `names` on the drive, in the volume
    /// that `index` holds; made again when it is another folder's.
    fn follow_folder(
        index: &Arc<Index>,
        root: &Path,
        names: &[&str],
    ) -> std::io::Result<fs_ntfs::Indexer> {
        follow_together(index, root, names, None)
    }

    /// Files made, renamed and removed between the common read of the file
    /// table and a folder's use of it are neither lost nor brought back, at
    /// the first read and at the one after a restart.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and administrator rights"]
    fn a_folder_that_uses_an_older_common_read_is_up_to_date() {
        let root = test_disk("CS-NTFS");
        let base = root.join(r"CenterSearch-tests\ntfs-shared");
        let _ = fs::remove_dir_all(&base);
        let b = base.join("b");
        fs::create_dir_all(base.join("a")).unwrap();
        fs::create_dir_all(b.join("sub")).unwrap();
        for name in ["goes.txt", "stays.txt", r"sub\x.txt"] {
            write(&b.join(name), 1);
        }
        let (one, two) = (index_for(&root), index_for(&root));
        let start = |index: &Arc<Index>, name, all: &Arc<fs_ntfs::Together>| {
            let names = ["CenterSearch-tests", "ntfs-shared", name];
            let ix = follow_together(index, &root, &names, Some(all.clone())).unwrap();
            assert!(ix.wait_ready(Duration::from_secs(60)));
            ix
        };
        let read = |ix: &fs_ntfs::Indexer| {
            let start = Instant::now();
            while full_reads(ix) == 0 {
                assert!(start.elapsed() < Duration::from_secs(60));
                thread::sleep(Duration::from_millis(10));
            }
        };
        let below = "CenterSearch-tests/ntfs-shared/b";

        let all = Arc::new(fs_ntfs::Together::default());
        let first = start(&one, "a", &all);
        write(&b.join("new.txt"), 2);
        fs::remove_file(b.join("goes.txt")).unwrap();
        fs::rename(b.join("sub"), b.join("renamed")).unwrap();
        let second = start(&two, "b", &all);
        folder_settles(&two, &root, below, "changed after the common read");
        assert_eq!(two.len(), 4);
        drop((first, second));

        write(&b.join("while stopped.txt"), 3);
        let all = Arc::new(fs_ntfs::Together::default());
        let first = start(&one, "a", &all);
        read(&first);
        fs::remove_file(b.join("stays.txt")).unwrap();
        write(&b.join("later.txt"), 4);
        let second = start(&two, "b", &all);
        read(&second);
        folder_settles(&two, &root, below, "restarted after the common read");
        assert!(two.find_path(V, &["stays.txt"]).is_none());
        assert!(two.find_path(V, &["later.txt"]).is_some());
        assert!(read_on(&second));
        drop((first, second));
        fs::remove_dir_all(&base).unwrap();
    }

    fn follow_together(
        index: &Arc<Index>,
        root: &Path,
        names: &[&str],
        together: Option<Arc<fs_ntfs::Together>>,
    ) -> std::io::Result<fs_ntfs::Indexer> {
        let config = fs_ntfs::Config {
            together,
            top: names.iter().map(|n| (*n).to_owned()).collect(),
            ..fs_ntfs::Config::default()
        };
        let folder = names.iter().fold(root.to_path_buf(), |p, n| p.join(n));
        fs_ntfs::Indexer::start_then(index.clone(), V, root.to_path_buf(), config, |top| {
            if index.volumes()[0].root_key != top {
                index.remove_volume(V);
                index
                    .add_volume(VolumeInfo {
                        id: V,
                        root: folder.display().to_string(),
                        separator: '\\',
                        label: "folder".into(),
                        root_key: top,
                    })
                    .unwrap();
            }
        })
    }

    /// Waits until the index of the folder `below` (with `/`) matches a
    /// fresh read of the whole drive cut to the folder.
    fn folder_settles(index: &Index, root: &Path, below: &str, what: &str) {
        let start = Instant::now();
        loop {
            let folder = root.join(below.replace('/', "\\"));
            let listed = from_index(index, &folder);
            let mut there: Listing = from_full_read(root)
                .into_iter()
                .filter_map(|(p, d, s, m)| {
                    Some((
                        p.strip_prefix(below)?.strip_prefix('/')?.to_owned(),
                        d,
                        s,
                        m,
                    ))
                })
                .collect();
            there.sort();
            if listed == there {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "{what}:\nin the index: {listed:#?}\non the drive: {there:#?}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn one_folder_is_followed_from_the_change_journal() {
        use std::sync::atomic::Ordering::Relaxed;
        let root = test_disk("CS-NTFS");
        let base = root.join(r"CenterSearch-tests\ntfs-folder");
        let _ = fs::remove_dir_all(&base);
        let (followed, other) = (base.join("followed"), base.join("other"));
        fs::create_dir_all(followed.join("sub")).unwrap();
        fs::create_dir_all(other.join(r"tree\deep")).unwrap();
        write(&followed.join(r"sub\a.txt"), 3);
        write(&other.join(r"tree\deep\b.txt"), 4);
        write(&other.join("c.txt"), 5);
        let names = ["CenterSearch-tests", "ntfs-folder", "followed"];
        let below = "CenterSearch-tests/ntfs-folder/followed";
        let index = index_for(&root);
        let settles = |what: &str| folder_settles(&index, &root, below, what);
        let ready = |ix: &fs_ntfs::Indexer| {
            let there = ix.wait_ready(Duration::from_secs(60));
            assert!(there, "{:?}", ix.stats().failure());
        };

        let ix = follow_folder(&index, &root, &names).unwrap();
        ready(&ix);
        settles("the first read");
        assert_eq!(index.len(), 2);
        thread::sleep(Duration::from_millis(500));
        let before = ix.stats().batches.load(Relaxed);
        for i in 0..500 {
            write(&other.join(format!("noise {i}.txt")), 1);
        }
        thread::sleep(Duration::from_secs(1));
        let after = ix.stats().batches.load(Relaxed);
        assert_eq!(before, after, "changes elsewhere are passed over");

        write(&followed.join("new.txt"), 7);
        settles("a file made");
        fs::rename(other.join("tree"), followed.join("tree")).unwrap();
        settles("a folder moved in");
        assert!(index.find_path(V, &["tree", "deep", "b.txt"]).is_some());
        // Made elsewhere and moved in at once.
        fs::create_dir_all(other.join(r"quick\in")).unwrap();
        write(&other.join(r"quick\in\q.txt"), 2);
        fs::rename(other.join("quick"), followed.join("quick")).unwrap();
        settles("a folder made elsewhere and moved in at once");
        assert!(index.find_path(V, &["quick", "in", "q.txt"]).is_some());
        // Moved in with files that have names elsewhere too.
        fs::create_dir_all(other.join(r"pack\deep")).unwrap();
        for (i, dir) in ["pack", r"pack\deep"].into_iter().enumerate() {
            let there = other.join(dir);
            write(&there.join("made here.txt"), 3);
            fs::hard_link(
                there.join("made here.txt"),
                other.join(format!("out {i}.txt")),
            )
            .unwrap();
            fs::hard_link(other.join("c.txt"), there.join("made there.txt")).unwrap();
        }
        thread::sleep(Duration::from_millis(500));
        fs::rename(other.join("pack"), followed.join("pack")).unwrap();
        settles("a folder of files with other names moved in");
        for name in ["made here.txt", "made there.txt"] {
            assert!(index.find_path(V, &["pack", "deep", name]).is_some());
        }
        fs::hard_link(other.join("c.txt"), followed.join("link.txt")).unwrap();
        settles("a second name inside for a file elsewhere");
        assert!(index.find_path(V, &["link.txt"]).is_some());
        write(&other.join("c.txt"), 50);
        settles("written through its name elsewhere");
        fs::remove_file(followed.join("link.txt")).unwrap();
        settles("the second name removed");
        fs::rename(followed.join("tree"), other.join("tree")).unwrap();
        settles("a folder moved out");
        fs::rename(followed.join("sub"), followed.join("renamed")).unwrap();
        settles("a folder renamed");

        // Read on from the saved place.
        drop(ix);
        write(&followed.join(r"renamed\while stopped.txt"), 1);
        fs::remove_file(followed.join("new.txt")).unwrap();
        let ix = follow_folder(&index, &root, &names).unwrap();
        ready(&ix);
        assert!(read_on(&ix), "{:?}", ix.stats().full_because());
        settles("changed while stopped");

        // Moved with the folder above it, the indexer stops; another folder
        // in its place is read in full.
        fs::rename(&base, root.join(r"CenterSearch-tests\ntfs-away")).unwrap();
        let start = Instant::now();
        while ix.is_running() {
            assert!(start.elapsed() < Duration::from_secs(10), "still running");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(ix.stats().failure().unwrap().contains("moved"));
        assert!(follow_folder(&index, &root, &names).is_err());
        fs::create_dir_all(&followed).unwrap();
        write(&followed.join("another.txt"), 1);
        let ix = follow_folder(&index, &root, &names).unwrap();
        ready(&ix);
        assert_eq!(full_reads(&ix), 1);
        settles("another folder in its place");
        assert_eq!(index.len(), 1);

        // Reached through a link it is left to the folder scan.
        let link = base.join("link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &followed])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let names = ["CenterSearch-tests", "ntfs-folder", "link"];
        let e = follow_folder(&index, &root, &names).err().unwrap();
        assert!(e.to_string().contains("link"), "{e}");
        drop(ix);
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(root.join(r"CenterSearch-tests\ntfs-away")).unwrap();
    }

    /// Ten folders of 1,000 files and a tiny one are together large enough:
    /// all go over to the NTFS reader. A folder on another drive is judged
    /// alone. With the large ones taken away the tiny one goes back.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disks, one filled, and administrator rights"]
    fn a_service_judges_the_folders_of_a_drive_together() {
        use with_service::{Run, online};

        filled_disk();
        let drive = |label| PathBuf::from(format!(r"{}\", test_drive(label)));
        let (ntfs, other) = (drive("CS-NTFS"), drive("CS-NTFS-LARGE"));
        let tiny = ntfs.join(r"CenterSearch-tests\tiny");
        let apart = other.join(r"CenterSearch-tests\apart");
        for d in [&tiny, &apart] {
            fs::create_dir_all(d).unwrap();
            write(&d.join("one.txt"), 1);
        }
        // Reached through a link, it is not counted and stays as it is.
        let link = ntfs.join(r"CenterSearch-tests\link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &tiny])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let run = Run::new("fsn-together", &[ntfs.clone(), other]);
        let mut below: Vec<String> = (0..10)
            .map(|i| format!(r"CenterSearch-tests\fill\d{i:04}"))
            .collect();
        below.push(r"CenterSearch-tests\tiny".into());
        let list: Vec<(u32, &str, &[u32])> = (1..)
            .zip(&below)
            .map(|(v, b)| (v, b.as_str(), &[][..]))
            .collect();
        let mut list = list;
        list.push((12, r"CenterSearch-tests\link", &[]));
        run.set_sources(&list);
        run.add_on_second_drive(20, r"CenterSearch-tests\apart");

        let start = Instant::now();
        let svc = run.start();
        online(&svc, 20, Duration::from_secs(60));
        let moved = |log: &str, folder: &Path| {
            let line = format!("{}: followed by the NTFS reader", folder.display());
            log.contains(&line)
        };
        while !below.iter().all(|b| moved(&run.log(), &ntfs.join(b))) {
            assert!(start.elapsed() < Duration::from_secs(60), "{}", run.log());
            thread::sleep(Duration::from_millis(50));
        }
        println!("all with the NTFS reader after {:?}", start.elapsed());
        let hits = |text: &str| svc.index().search(&SearchRequest::text(text)).total;
        assert_eq!(hits("0007.txt"), 10);
        assert_eq!(hits("one.txt"), 3);
        for (i, b) in below.iter().enumerate() {
            let volume = run.sources()[i].volume;
            assert!(volume > 20, "{volume}");
            let there = fs::read_dir(ntfs.join(b)).unwrap().count();
            let listed = svc.index().volume_stats(index_store::VolumeId(volume));
            assert_eq!(listed.unwrap().0, there, "{b}");
        }
        write(&tiny.join("probe.txt"), 1);
        let made = Instant::now();
        while hits("probe.txt") == 0 {
            assert!(made.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        fs::remove_file(tiny.join("probe.txt")).unwrap();
        thread::sleep(Duration::from_secs(2));
        svc.stop();
        let log = run.log();
        assert!(!moved(&log, &apart) && !moved(&log, &link), "{log}");
        assert!(!log.contains("not used"), "{log}");
        let sources = run.sources();
        assert_eq!(sources.len(), 13);

        // Read on from the saved place, all of them, and none changed again.
        let before = log.len();
        let start = Instant::now();
        let svc = run.start();
        for s in &sources {
            online(&svc, s.volume, Duration::from_secs(60));
        }
        println!("after a restart up to date in {:?}", start.elapsed());
        thread::sleep(Duration::from_secs(5));
        svc.stop();
        let log = run.log()[before..].to_owned();
        let read_on = log.matches("read on from the saved place").count();
        assert_eq!(read_on, 11, "{log}");
        assert!(!log.contains(": followed by the NTFS reader"), "{log}");

        // The tiny one alone.
        let before = run.log().len();
        let last = sources[10].volume;
        run.set_sources(&[(last, r"CenterSearch-tests\tiny", &[])]);
        let start = Instant::now();
        let svc = run.start();
        let back = format!("{}: followed by the folder scan", tiny.display());
        while !run.log()[before..].contains(&back) {
            assert!(start.elapsed() < Duration::from_secs(30), "{}", run.log());
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(svc.index().search(&SearchRequest::text("one.txt")).total, 1);
        svc.stop();
        println!("peak memory {} MB", peak_mb());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&tiny).unwrap();
        fs::remove_dir_all(&apart).unwrap();
    }

    /// The filled folder (10,000 files) goes over to the NTFS reader while
    /// it is searched, and is read on from the saved place after a restart;
    /// a small folder goes with it; the drive then replaces both.
    #[test]
    #[ignore = "needs the Windows VM's filled NTFS test disk and administrator rights"]
    fn a_service_gives_a_large_folder_the_ntfs_reader() {
        use with_service::{Run, found, online};

        filled_disk();
        let ntfs = PathBuf::from(format!(r"{}\", test_drive("CS-NTFS")));
        let tests = ntfs.join("CenterSearch-tests");
        let (fill, small) = (tests.join("fill"), tests.join("small"));
        let extra = fill.join(r"d0000\while stopped.txt");
        let _ = fs::remove_file(&extra);
        fs::create_dir_all(&small).unwrap();
        write(&small.join("one.txt"), 1);
        let run = Run::new("fsn-folder", std::slice::from_ref(&ntfs));
        run.set_sources(&[
            (1, r"CenterSearch-tests\fill", &[]),
            (2, r"CenterSearch-tests\small", &[]),
        ]);
        let entries = fs_ntfs::usable(None, &ntfs).unwrap();
        println!("file records on the drive: {entries}");

        let hits = |svc: &service::Service| {
            let found = svc.index().search(&SearchRequest::text("0007.txt"));
            found.total
        };
        let start = Instant::now();
        let svc = run.start();
        online(&svc, 1, Duration::from_secs(60));
        println!("scanned after {:?}", start.elapsed());
        let scanned = from_index(svc.index(), &fill);
        assert!(scanned.len() > 10_000);
        while ![&fill, &small].iter().all(|folder| {
            let line = format!("{}: followed by the NTFS reader", folder.display());
            run.log().contains(&line)
        }) {
            assert_eq!(hits(&svc), 10, "each file once at any time");
            assert!(start.elapsed() < Duration::from_secs(60), "{}", run.log());
        }
        println!("NTFS reader in place after {:?}", start.elapsed());
        let read = from_index(svc.index(), &fill);
        assert!(read == scanned, "the file table gives another list");
        assert_eq!(hits(&svc), 10);
        let sources = run.sources();
        let (large, little) = (sources[0].volume, sources[1].volume);
        assert_eq!(sources.len(), 2);
        assert!(large > 2 && little > 2);
        let made = Instant::now();
        write(&fill.join("probe.txt"), 1);
        found(&svc, large, &["probe.txt"]);
        println!("a new file found after {:?}", made.elapsed());
        fs::remove_file(fill.join("probe.txt")).unwrap();
        svc.stop();
        let log = run.log();
        assert!(!log.contains("NTFS reader not used"), "{log}");

        write(&extra, 1);
        let before = run.log().len();
        let start = Instant::now();
        let svc = run.start();
        online(&svc, large, Duration::from_secs(60));
        println!("after a restart up to date in {:?}", start.elapsed());
        found(&svc, large, &["d0000", "while stopped.txt"]);
        while !run.log()[before..].contains("read on from the saved place") {
            assert!(start.elapsed() < Duration::from_secs(10), "{}", run.log());
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_secs(1));
        assert_eq!(run.sources()[0].volume, large, "it keeps its reader");
        svc.stop();

        run.set_sources(&[
            (large, r"CenterSearch-tests\fill", &[]),
            (little, r"CenterSearch-tests\small", &[]),
            (50, "", &[large, little]),
        ]);
        let start = Instant::now();
        let svc = run.start();
        while run.sources().len() > 1 {
            assert!(hits(&svc) <= 10, "no file twice");
            assert!(start.elapsed() < Duration::from_secs(60), "{}", run.log());
        }
        assert_eq!(hits(&svc), 10);
        found(&svc, 50, &["CenterSearch-tests", "small", "one.txt"]);
        svc.stop();
        println!("peak memory {} MB", peak_mb());
        fs::remove_file(&extra).unwrap();
        fs::remove_dir_all(&small).unwrap();
    }

    fn start(index: &Arc<Index>, root: &Path) -> fs_ntfs::Indexer {
        let ix = fs_ntfs::Indexer::start(
            index.clone(),
            V,
            root.to_path_buf(),
            fs_ntfs::Config::default(),
        )
        .unwrap();
        assert!(
            ix.wait_ready(Duration::from_secs(60)),
            "not ready: {:?}",
            ix.stats().failure()
        );
        ix
    }

    fn full_reads(ix: &fs_ntfs::Indexer) -> u64 {
        ix.stats()
            .full_reads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the indexer read on from the saved place, whatever it read
    /// once more after that.
    fn read_on(ix: &fs_ntfs::Indexer) -> bool {
        matches!(ix.stats().full_because(), None | Some(fs_ntfs::ONCE_MORE))
    }

    /// `fsutil usn` with `args`: whether it worked, and what it printed.
    fn fsutil_usn(args: &[&str]) -> (bool, String) {
        let out = std::process::Command::new("fsutil")
            .arg("usn")
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn journal_on(drive: &str) -> bool {
        fsutil_usn(&["queryjournal", drive]).0
    }

    /// Deletes the drive's change journal, returning once it is gone.
    fn delete_journal(drive: &str) {
        let (ok, text) = fsutil_usn(&["deletejournal", "/n", drive]);
        assert!(ok, "deleting the journal: {text}");
        assert!(!journal_on(drive));
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn changes_made_while_stopped_are_caught_up() {
        let (root, d, index, ix) = follow("ntfs-restart", Vec::new());
        write(&d.join("before.txt"), 1);
        fs::create_dir(d.join("kept")).unwrap();
        settles(&index, &ix, &root, "first changes");
        drop(ix);

        write(&d.join("while stopped.txt"), 2);
        fs::create_dir(d.join("made while stopped")).unwrap();
        write(&d.join("made while stopped").join("inner.txt"), 3);
        fs::rename(d.join("kept"), d.join("kept renamed")).unwrap();
        fs::remove_file(d.join("before.txt")).unwrap();

        let ix = start(&index, &root);
        assert!(
            read_on(&ix),
            "read in full: {:?}",
            ix.stats().full_because()
        );
        assert_eq!(index.state(V), Some(VolumeState::Online));
        settles(&index, &ix, &root, "changes made while stopped");
        write(&d.join("after.txt"), 4);
        settles(&index, &ix, &root, "followed on after catching up");
    }

    /// Changes the journal does not hold (made by Linux): the saved place is
    /// put past them. The index stays online while the drive is read once
    /// more, and then has them.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn changes_the_journal_does_not_hold_are_found_after_a_start() {
        let (root, d, index, ix) = follow("ntfs-once-more", Vec::new());
        write(&d.join("gone.txt"), 1);
        settles(&index, &ix, &root, "first changes");
        drop(ix);
        let before = index.cursor(V).unwrap();
        fs::remove_file(d.join("gone.txt")).unwrap();
        write(&d.join("by linux.txt"), 2);
        // A second index, read now, has the place after the changes.
        let other = index_for(&root);
        drop(start(&other, &root));
        assert_ne!(other.cursor(V).unwrap(), before);
        index.set_cursor(V, other.cursor(V).unwrap());

        let ix = start(&index, &root);
        assert!(read_on(&ix), "{:?}", ix.stats().full_because());
        let started = Instant::now();
        while full_reads(&ix) == 0 && started.elapsed() < Duration::from_secs(60) {
            assert_eq!(index.state(V), Some(VolumeState::Online));
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(full_reads(&ix), 1);
        settles(&index, &ix, &root, "changes the journal does not hold");
        write(&d.join("after.txt"), 3);
        settles(&index, &ix, &root, "followed on after reading once more");
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn a_saved_place_that_cannot_be_trusted_leads_to_a_full_read() {
        let drive = test_drive("CS-NTFS");
        let (root, _d, index, ix) = follow("ntfs-untrusted", Vec::new());
        drop(ix);
        let saved = fs_ntfs::Cursor::from_bytes(&index.cursor(V).unwrap()).unwrap();
        let check = |cursor: fs_ntfs::Cursor, why: &str| {
            index.set_cursor(V, cursor.to_bytes());
            let ix = start(&index, &root);
            assert_eq!(full_reads(&ix), 1, "{why}");
            assert_eq!(ix.stats().full_because(), Some(why));
            settles(&index, &ix, &root, why);
        };
        let other = fs_generic::DriveId {
            serial: saved.drive.serial ^ 1,
            ..saved.drive
        };
        check(
            fs_ntfs::Cursor {
                drive: other,
                ..saved
            },
            "the place saved is another drive's",
        );
        check(
            fs_ntfs::Cursor {
                next: saved.next + (1 << 40),
                ..saved
            },
            "the change journal no longer holds the saved place",
        );
        delete_journal(&drive);
        let (ok, text) = fsutil_usn(&["createjournal", "m=33554432", "a=8388608", &drive]);
        assert!(ok, "making the journal: {text}");
        check(saved, "the change journal was made again");
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn a_drive_without_a_journal_gets_one_and_a_full_read() {
        let drive = test_drive("CS-NTFS");
        let (root, d, index, ix) = follow("ntfs-no-journal", Vec::new());
        drop(ix);
        delete_journal(&drive);
        let ix = start(&index, &root);
        assert!(journal_on(&drive), "no journal made");
        eprintln!("{}", fsutil_usn(&["queryjournal", &drive]).1);
        assert!(
            ix.stats()
                .journal_made
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert_eq!(
            ix.stats().full_because(),
            Some("the change journal was just switched on")
        );
        write(&d.join("a.txt"), 1);
        settles(&index, &ix, &root, "followed with the new journal");

        // Deleted while the indexer runs: made again, then a full read. The
        // indexer may make it again before `fsutil` could look, so only the
        // deleting is checked.
        let (ok, text) = fsutil_usn(&["deletejournal", "/n", &drive]);
        assert!(ok, "deleting the journal: {text}");
        write(&d.join("b.txt"), 2);
        let started = Instant::now();
        while full_reads(&ix) < 2 && started.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(full_reads(&ix), 2, "{:?}", ix.stats().failure());
        assert!(journal_on(&drive));
        settles(
            &index,
            &ix,
            &root,
            "followed after the journal was made again",
        );
        assert!(ix.is_running());
    }

    /// "Safely remove" with the indexer running: the indexer closes the
    /// drive and the eject goes through. The ejected disk is seen again
    /// only after a VM restart, so this test runs last (by name) and the
    /// others need a restart after it.
    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn safely_removing_the_drive_stops_the_indexer() {
        let drive = test_drive("CS-NTFS");
        let (_root, _d, _index, ix) = follow("ntfs-eject", Vec::new());
        let letter = drive.trim_end_matches(':');
        let eject = || {
            let out = std::process::Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    r"C:\CenterSearch\tools\win-eject.ps1",
                    letter,
                ])
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            said + &String::from_utf8_lossy(&out.stderr)
        };
        let mut text = eject();
        // The indexer let go at the first "Safely remove", vetoed or not.
        assert!(!ix.is_running(), "eject: {text}");
        assert_eq!(ix.stats().failure().as_deref(), Some(fs_generic::REMOVAL));
        // Windows may hold the volume for a moment after many writes (the
        // earlier tests'); then "Safely remove" is refused and tried again.
        let mut tries = 1;
        while !text.contains("EJECTED") && tries < 6 {
            println!("try {tries}: {text}");
            thread::sleep(Duration::from_secs(2));
            text = eject();
            tries += 1;
        }
        println!("try {tries}: {text}");
        assert!(text.contains("EJECTED"), "eject: {text}");
    }

    #[test]
    #[ignore = "needs the Windows VM's NTFS test disk and an administrator"]
    fn read_into_switches_the_volume_online_and_leaves_out_excluded_folders() {
        let root = test_disk("CS-NTFS");
        let dir = root.join("CenterSearch-tests").join("ntfs-into");
        fill(&dir);
        let index = index_for(&root);
        let all = fs_ntfs::read_into(&index, V, &root, &[]).unwrap();
        assert_eq!(index.state(V), Some(VolumeState::Online));
        assert_eq!(index.volume_stats(V).unwrap().0, all.entries);

        let excluded = dir.join("a renamed");
        let less = fs_ntfs::read_into(&index, V, &root, &[excluded]).unwrap();
        // The folder, its 200 files, its folder b and b's 50 files.
        assert_eq!(all.entries - less.entries, 1 + 200 + 1 + 50);
    }

    /// CS-NTFS, filled with 10 folders of 1,000 empty files in `CenterSearch-tests\fill`.
    fn filled_disk() -> PathBuf {
        let root = test_disk("CS-NTFS");
        assert!(
            root.join(r"CenterSearch-tests\fill\filled.txt").exists(),
            "CS-NTFS is not filled"
        );
        root
    }

    /// Waits until the index lists `names` (below the top folder) or, with
    /// `there` false, no longer lists them.
    fn wait_for(index: &Index, names: &[&str], there: bool) {
        let start = Instant::now();
        while index.find_path(V, names).is_some() != there {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "{names:?} never {}",
                if there { "listed" } else { "gone" }
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Time from writing a new file until the index lists it, 10 times in
    /// the folder `CenterSearch-tests\<dir>`: fastest, middle, slowest.
    fn change_delays(index: &Index, root: &Path, dir: &str) -> [Duration; 3] {
        let folder = root.join("CenterSearch-tests").join(dir);
        fs::create_dir_all(&folder).unwrap();
        wait_for(index, &["CenterSearch-tests", dir], true);
        let mut delays = Vec::new();
        for i in 0..10 {
            let name = format!("probe {i}.txt");
            let start = Instant::now();
            fs::write(folder.join(&name), b"x").unwrap();
            wait_for(index, &["CenterSearch-tests", dir, &name], true);
            delays.push(start.elapsed());
            fs::remove_file(folder.join(&name)).unwrap();
            wait_for(index, &["CenterSearch-tests", dir, &name], false);
        }
        delays.sort();
        [delays[0], delays[5], delays[9]]
    }

    /// Time from renaming a filled folder of 1,000 files until the index
    /// lists a file under the new name; the folder is renamed back.
    fn folder_rename(index: &Index, root: &Path) -> Duration {
        let fill = root.join(r"CenterSearch-tests\fill");
        let start = Instant::now();
        fs::rename(fill.join("d0001"), fill.join("d0001 renamed")).unwrap();
        let file = [
            "CenterSearch-tests",
            "fill",
            "d0001 renamed",
            "file 0000.txt",
        ];
        wait_for(index, &file, true);
        let took = start.elapsed();
        fs::rename(fill.join("d0001 renamed"), fill.join("d0001")).unwrap();
        wait_for(
            index,
            &["CenterSearch-tests", "fill", "d0001", "file 0000.txt"],
            true,
        );
        took
    }

    /// This test program's peak memory in MB, as Windows reports it.
    fn peak_mb() -> u64 {
        let pid = std::process::id();
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!("(Get-Process -Id {pid}).PeakWorkingSet64"),
            ])
            .output()
            .unwrap();
        let bytes: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        bytes / 1_000_000
    }

    /// fs-ntfs on CS-NTFS (10,000 filled files): full read, index memory,
    /// change delay, catch-up after a restart, peak memory. Release build:
    ///
    ///     fs_ntfs.exe --ignored --exact windows::measure_10k_ntfs --nocapture
    #[test]
    #[ignore = "measurement, run by hand in the Windows VM"]
    fn measure_10k_ntfs() {
        use std::sync::atomic::Ordering::Relaxed;
        let root = filled_disk();
        let dir = root.join(r"CenterSearch-tests\measure-ntfs");
        let _ = fs::remove_dir_all(&dir);
        let index = index_for(&root);
        let config = fs_ntfs::Config::default;

        let start = Instant::now();
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config()).unwrap();
        assert!(
            ix.wait_ready(Duration::from_secs(3_600)),
            "{:?}",
            ix.stats().failure()
        );
        println!(
            "fs-ntfs full read: {} entries, read {} ms, ready after {:?}",
            index.len(),
            ix.stats().last_read_ms.load(Relaxed),
            start.elapsed()
        );
        println!("index memory {} MB", index.memory_bytes() / 1_000_000);
        let [fast, middle, slow] = change_delays(&index, &root, "measure-ntfs");
        println!("new file listed after: fastest {fast:?}, middle {middle:?}, slowest {slow:?}");
        println!(
            "folder of 1,000 renamed, listed after {:?}",
            folder_rename(&index, &root)
        );

        drop(ix);
        let start = Instant::now();
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config()).unwrap();
        assert!(ix.wait_ready(Duration::from_secs(600)));
        assert!(read_on(&ix), "{:?}", ix.stats().full_because());
        println!("restart, no changes: ready after {:?}", start.elapsed());

        drop(ix);
        let stopped = dir.join("made while stopped");
        fs::create_dir(&stopped).unwrap();
        for i in 0..1_000 {
            fs::write(stopped.join(format!("file {i:04}.txt")), b"").unwrap();
        }
        let start = Instant::now();
        let ix = fs_ntfs::Indexer::start(index.clone(), V, root.clone(), config()).unwrap();
        assert!(ix.wait_ready(Duration::from_secs(600)));
        let ready = start.elapsed();
        let last = [
            "CenterSearch-tests",
            "measure-ntfs",
            "made while stopped",
            "file 0999.txt",
        ];
        wait_for(&index, &last, true);
        assert!(read_on(&ix), "{:?}", ix.stats().full_because());
        println!(
            "restart after 1,000 files made while stopped: ready after {ready:?}, all listed after {:?}",
            start.elapsed()
        );
        drop(ix);
        fs::remove_dir_all(&dir).unwrap();
        println!("peak memory {} MB", peak_mb());
    }

    /// fs-generic on CS-NTFS, for comparison with [`measure_10k_ntfs`]:
    /// full scan, index memory, change delay, full scans done, peak
    /// memory. Release build:
    ///
    ///     fs_ntfs.exe --ignored --exact windows::measure_10k_generic --nocapture
    #[test]
    #[ignore = "measurement, run by hand in the Windows VM"]
    fn measure_10k_generic() {
        use std::sync::atomic::Ordering::Relaxed;
        let root = filled_disk();
        let dir = root.join(r"CenterSearch-tests\measure-generic");
        let _ = fs::remove_dir_all(&dir);
        let index = Arc::new(Index::new());
        index
            .add_volume(VolumeInfo {
                id: V,
                root: root.display().to_string(),
                separator: '\\',
                label: "CS-NTFS".into(),
                root_key: fs_generic::ROOT_KEY,
            })
            .unwrap();

        let start = Instant::now();
        let ix = fs_generic::Indexer::start(
            index.clone(),
            V,
            root.clone(),
            fs_generic::Config::default(),
        )
        .unwrap();
        assert!(ix.wait_ready(Duration::from_secs(3_600)));
        println!(
            "fs-generic full scan: {} entries, scan {} ms, ready after {:?}",
            index.len(),
            ix.stats().last_scan_ms.load(Relaxed),
            start.elapsed()
        );
        println!("index memory {} MB", index.memory_bytes() / 1_000_000);
        let [fast, middle, slow] = change_delays(&index, &root, "measure-generic");
        println!("new file listed after: fastest {fast:?}, middle {middle:?}, slowest {slow:?}");
        println!(
            "full scans so far {}, cut short {}",
            ix.stats().scans.load(Relaxed),
            ix.stats().cut_short.load(Relaxed)
        );
        println!(
            "folder of 1,000 renamed, listed after {:?}",
            folder_rename(&index, &root)
        );
        println!(
            "full scans so far {}, cut short {}",
            ix.stats().scans.load(Relaxed),
            ix.stats().cut_short.load(Relaxed)
        );
        drop(ix);
        fs::remove_dir_all(&dir).unwrap();
        println!("peak memory {} MB", peak_mb());
    }
}

/// The service inside the test program, on real drives (the VMs' test
/// disks): its own data folder, and the system's drives limited to the
/// given top folders, each a whole-drive source (volumes 1, 2, ...).
mod with_service {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use fs_generic::{DriveInfo, DriveSource, SystemDrives};
    use index_store::{VolumeId, VolumeState};
    use service::settings::Source;
    use service::{Config, Folders, Log, Service, Settings, SettingsFile, Timing};

    fn same(a: &Path, b: &Path) -> bool {
        let t = |p: &Path| {
            let s = p.display().to_string();
            let s = s.trim_end_matches(['\\', '/']).to_owned();
            if cfg!(windows) { s.to_lowercase() } else { s }
        };
        t(a) == t(b)
    }

    /// The system's drives, those at `0` only.
    struct Only(Vec<PathBuf>);

    impl DriveSource for Only {
        fn drives(&mut self) -> Vec<DriveInfo> {
            SystemDrives
                .drives()
                .into_iter()
                .filter(|d| self.0.iter().any(|r| same(r, &d.root)))
                .collect()
        }
    }

    pub struct Run {
        pub dir: PathBuf,
        roots: Vec<PathBuf>,
    }

    impl Run {
        /// A fresh data folder whose settings make each of `roots` a source.
        pub fn new(name: &str, roots: &[PathBuf]) -> Self {
            // In the Windows VM next to the test program: E: there is the
            // FAT32 test disk, not the host's test folder.
            let dir = if cfg!(windows) {
                let dir = Path::new(r"C:\CenterSearch\tests").join(name);
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(&dir).unwrap();
                dir
            } else {
                centersearch_tests::test_dir(name)
            };
            let folders = Folders::under(&dir.join("data"));
            fs::create_dir_all(&folders.settings).unwrap();
            let (mut file, _) = SettingsFile::load(&folders.settings_file());
            file.settings = Settings {
                sources: roots
                    .iter()
                    .zip(1..)
                    .map(|(r, v)| {
                        let id = fs_generic::drive_id(r).unwrap();
                        Source {
                            volume: v,
                            drive: format!("{}-{}", id.serial, id.size),
                            ..Source::default()
                        }
                    })
                    .collect(),
                ..Settings::default()
            };
            file.save().unwrap();
            Self {
                dir,
                roots: roots.to_vec(),
            }
        }

        /// Sources on the first drive instead: volume, folder below its top
        /// folder (none: the drive), and the volumes it replaces.
        #[cfg(windows)]
        pub fn set_sources(&self, list: &[(u32, &str, &[u32])]) {
            let (mut file, _) = SettingsFile::load(&self.folders().settings_file());
            let drive = file.settings.sources[0].drive.clone();
            let source = |&(volume, below, replaces): &(u32, &str, &[u32])| Source {
                volume,
                drive: drive.clone(),
                below: below.into(),
                replaces: replaces.to_vec(),
                ..Source::default()
            };
            file.settings.sources = list.iter().map(source).collect();
            file.save().unwrap();
        }

        /// A folder on the second drive as well.
        #[cfg(windows)]
        pub fn add_on_second_drive(&self, volume: u32, below: &str) {
            let (mut file, _) = SettingsFile::load(&self.folders().settings_file());
            let id = fs_generic::drive_id(&self.roots[1]).unwrap();
            file.settings.sources.push(Source {
                volume,
                drive: format!("{}-{}", id.serial, id.size),
                below: below.into(),
                ..Source::default()
            });
            file.save().unwrap();
        }

        #[cfg(windows)]
        pub fn sources(&self) -> Vec<Source> {
            let (file, _) = SettingsFile::load(&self.folders().settings_file());
            file.settings.sources
        }

        fn folders(&self) -> Folders {
            Folders::under(&self.dir.join("data"))
        }

        pub fn start(&self) -> Service {
            let folders = self.folders();
            let channel = if cfg!(windows) {
                format!(r"\\.\pipe\CenterSearch-fsntfs-{}", std::process::id())
            } else {
                self.dir.join("tray.sock").display().to_string()
            };
            Service::start(Config {
                log: Log::to_folder(folders.logs.as_ref().unwrap()),
                folders,
                secure_folders: false,
                channel,
                tray_program: std::env::current_exe().unwrap(),
                drives: Box::new(Only(self.roots.clone())),
                timing: Timing {
                    poll: Duration::from_millis(200),
                    ..Timing::default()
                },
                network: std::sync::Arc::new(service::SystemNetwork),
                access: None,
                on_stop_request: None,
                plugins: service::PluginConfig::default(),
                peers: service::PeerConfig::default(),
            })
            .unwrap()
        }

        pub fn log(&self) -> String {
            fs::read_to_string(self.folders().logs.unwrap().join("service.log")).unwrap_or_default()
        }

        /// Waits until the log holds `text`, at most `limit`.
        pub fn log_says(&self, text: &str, limit: Duration) {
            let start = Instant::now();
            while !self.log().contains(text) {
                assert!(
                    start.elapsed() < limit,
                    "the log never said {text:?}:\n{}",
                    self.log()
                );
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Waits until volume `v` is online, at most `limit`.
    pub fn online(svc: &Service, v: u32, limit: Duration) {
        let start = Instant::now();
        while svc.index().state(VolumeId(v)) != Some(VolumeState::Online) {
            assert!(start.elapsed() < limit, "volume {v} never online");
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits until volume `v` holds the path `names`, at most 10 s.
    pub fn found(svc: &Service, v: u32, names: &[&str]) {
        let start = Instant::now();
        while svc.index().find_path(VolumeId(v), names).is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{names:?} not found on volume {v} within 10 s"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// fs-generic with a full read given (fs-ntfs's on Linux): the read's list
/// is the index, under its top folder key, and a file made afterwards gets
/// a key above the list's highest, in the right folder.
#[test]
fn fs_generic_follows_on_from_a_full_read_it_is_given() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use index_store::{Index, VolumeId, VolumeInfo};

    const V: VolumeId = VolumeId(3);
    const TOP: u64 = fs_ntfs::record::ROOT;
    let root = centersearch_tests::test_dir("fsn-handover").join("drive");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("a.txt"), b"1").unwrap();
    let index = Arc::new(Index::new());
    index
        .add_volume(VolumeInfo {
            id: V,
            root: root.display().to_string(),
            separator: std::path::MAIN_SEPARATOR,
            label: "test".into(),
            root_key: TOP,
        })
        .unwrap();
    let entry = |key, parent, name: &str, is_dir| NewEntry {
        key,
        parent,
        name: name.into(),
        size: 1,
        modified: 0,
        created: 0,
        is_dir,
        hidden: false,
        system: false,
    };
    let list = vec![
        entry(100, TOP, "sub", true),
        entry(200, 100, "a.txt", false),
    ];
    let read: Arc<fs_generic::ReadAll> =
        Arc::new(move |_: &Path, _: &[std::path::PathBuf]| Ok(list.clone()));
    let config = fs_generic::Config {
        full_read: Some(fs_generic::FullRead(read)),
        ..fs_generic::Config::default()
    };
    let ix = fs_generic::Indexer::start(index.clone(), V, root.clone(), config).unwrap();
    assert!(ix.wait_ready(Duration::from_secs(30)), "no first read");
    assert_eq!(index.find_path(V, &["sub", "a.txt"]), Some(200));
    assert_eq!(index.len(), 2);

    fs::write(root.join("sub").join("b.txt"), b"22").unwrap();
    let start = Instant::now();
    let key = loop {
        if let Some(k) = index.find_path(V, &["sub", "b.txt"]) {
            break k;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "b.txt never came"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(key > 200, "key {key}");
    assert_eq!(index.find_child(V, 100, "b.txt"), Some(key));
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::process::{Command, Stdio};

    const MOUNT: &str = "/mnt/cs-ntfs";

    /// Mounts CS-NTFS-LINUX with `driver` for the life of the value.
    struct Mounted;

    impl Mounted {
        fn with(driver: &str) -> Self {
            let device = fs::canonicalize("/dev/disk/by-label/CS-NTFS-LINUX")
                .expect("CS-NTFS-LINUX is not attached");
            fs::create_dir_all(MOUNT).unwrap();
            let _ = Command::new("umount")
                .arg(MOUNT)
                .stderr(Stdio::null())
                .status();
            let status = match driver {
                "ntfs3" => Command::new("mount")
                    .args(["-t", "ntfs3"])
                    .arg(&device)
                    .arg(MOUNT)
                    .status(),
                _ => Command::new("ntfs-3g").arg(&device).arg(MOUNT).status(),
            }
            .unwrap();
            assert!(status.success(), "mounting with {driver} failed");
            Mounted
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = Command::new("umount")
                .arg(MOUNT)
                .stderr(Stdio::null())
                .status();
        }
    }

    fn check(driver: &str) {
        let _mounted = Mounted::with(driver);
        let root = Path::new(MOUNT);
        fill(
            &root
                .join("CenterSearch-tests")
                .join(format!("read-{driver}")),
        );
        // Opening writes the drive's pending changes out first.
        let device = fs_ntfs::device::open(root).unwrap();
        let (ntfs, generic) = both(root, &device, false);
        assert!(ntfs.len() > 250, "only {} entries", ntfs.len());
        same(&ntfs, &generic, false);
    }

    #[test]
    #[ignore = "needs the Linux VM's NTFS test disk and root"]
    fn full_read_under_ntfs3_lists_what_a_folder_scan_lists() {
        check("ntfs3");
    }

    #[test]
    #[ignore = "needs the Linux VM's NTFS test disk and root"]
    fn full_read_under_ntfs_3g_lists_what_a_folder_scan_lists() {
        check("ntfs-3g");
    }

    /// The service reads CS-NTFS-LINUX (ntfs3) from its file table, then
    /// fs-generic follows: a file made afterwards is found.
    #[test]
    #[ignore = "needs the Linux VM's NTFS test disk and root"]
    fn a_service_reads_ntfs_drives_from_the_file_table() {
        use std::time::Duration;
        use with_service::{Run, found, online};

        let _mounted = Mounted::with("ntfs3");
        let root = Path::new(MOUNT).to_path_buf();
        let dir = ["CenterSearch-tests", "service"];
        fs::create_dir_all(root.join(dir[0]).join(dir[1])).unwrap();
        let run = Run::new("fsn-service", std::slice::from_ref(&root));
        let svc = run.start();
        online(&svc, 1, Duration::from_secs(60));
        for line in ["read from the NTFS file table", "changes followed by"] {
            run.log_says(&format!("{MOUNT}: {line}"), Duration::from_secs(5));
        }
        let log = run.log();
        assert!(!log.contains("NTFS reader not used"), "{log}");
        fs::write(root.join(dir[0]).join(dir[1]).join("after.txt"), b"1").unwrap();
        found(&svc, 1, &[dir[0], dir[1], "after.txt"]);
        svc.stop();
    }
}

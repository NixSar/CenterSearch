//! The Linux VM's readers.

use std::process::{Command, Stdio};

use super::*;

/// fs-generic on the VM's own disk.
#[test]
#[ignore = "Linux test VM only, as root"]
fn small_folder_new_files_need_no_scan() {
    let folder = centersearch_tests::test_dir("retest-small-drive");
    let drive = folder_drive(&folder, "ext4");
    let (svc, _) = start("retest-small", drive_source(&drive), vec![drive], timing());
    new_files_need_no_scan(&svc, &folder, &[]);
    svc.stop();
}

#[test]
#[ignore = "Linux test VM only, as root"]
fn fat32_new_files_need_no_scan() {
    generic_on_test_disk("FAT32");
}

#[test]
#[ignore = "Linux test VM only, as root"]
fn exfat_new_files_need_no_scan() {
    generic_on_test_disk("exFAT");
}

const NTFS_MOUNT: &str = "/mnt/cs-ntfs";

fn unmount_ntfs() {
    let _ = Command::new("umount")
        .arg(NTFS_MOUNT)
        .stderr(Stdio::null())
        .status();
}

/// CS-NTFS-LINUX mounted with ntfs3 for the life of the value.
struct Mounted;

impl Mounted {
    fn new() -> Self {
        let device = fs::canonicalize("/dev/disk/by-label/CS-NTFS-LINUX")
            .expect("CS-NTFS-LINUX is not attached");
        fs::create_dir_all(NTFS_MOUNT).unwrap();
        unmount_ntfs();
        let done = Command::new("mount")
            .args(["-t", "ntfs3"])
            .arg(&device)
            .arg(NTFS_MOUNT)
            .status()
            .unwrap();
        assert!(done.success(), "mounting CS-NTFS-LINUX failed");
        Mounted
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        unmount_ntfs();
    }
}

/// fs-ntfs's full read of CS-NTFS-LINUX, fs-generic following its changes.
#[test]
#[ignore = "Linux test VM only, as root"]
fn ntfs_new_files_need_no_full_read() {
    let _mounted = Mounted::new();
    let root = PathBuf::from(NTFS_MOUNT);
    let below = ["CenterSearch-tests", "retest"];
    let folder = root.join(below[0]).join(below[1]);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let drive = real_drive(&root);
    let (svc, logs) = start("retest-ntfs", drive_source(&drive), vec![drive], timing());
    new_files_need_no_scan(&svc, &folder, &below);
    assert!(
        ntfs_reader_ran(&logs),
        "the NTFS reader did not read CS-NTFS-LINUX"
    );
    svc.stop();
}

const CIFS_MOUNT: &str = "/mnt/cs-cifs";
const SERVED: &str = "/srv/cs-share";
const NEW: &str = "cs-retest-new.txt";

/// fs-network on the CIFS mount, which reports no changes: a new file is
/// listed by a scheduled rescan (the source's minutes, of 1 s each here),
/// and no more scans run than the schedule allows in that time (one
/// unscheduled scan could still hide in that limit).
#[test]
#[ignore = "Linux test VM only, as root, with the share mounted"]
fn network_folder_is_scanned_on_schedule_only() {
    let mounts = fs_network::system_mounts();
    assert!(
        fs_network::mount_of(&mounts, Path::new(CIFS_MOUNT)).is_some(),
        "{CIFS_MOUNT} is not a network mount: mount it first"
    );
    let source = Source {
        volume: V,
        drive: fs_network::key_of(CIFS_MOUNT),
        place: CIFS_MOUNT.into(),
        owner: "0".into(),
        ..Source::default()
    };
    let every = Duration::from_secs(u64::from(source.rescan_minutes()));
    let timing = Timing {
        rescan_minute: Duration::from_secs(1),
        ..timing()
    };
    let (svc, _) = start("retest-network", source, Vec::new(), timing);
    listed(&svc, Duration::from_secs(120));
    let start = Instant::now();
    let before = counts(&svc);
    // One file: the mount itself shows a new name only after its own
    // cache of the folder has run out, up to a minute or so later.
    let new = Path::new(SERVED).join(NEW);
    fs::write(&new, b"1").unwrap();
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let found = || svc.index().find_path(VolumeId(V), &[NEW]).is_some();
        wait("the new file listed", Duration::from_secs(180), found);
    }));
    let (after, took) = (counts(&svc), start.elapsed());
    let _ = fs::remove_file(&new);
    assert!(made.is_ok(), "the new file was not listed by a rescan");
    println!("scans and starts before {before:?}, after {after:?}, in {took:?}");
    assert_eq!(after.1, before.1, "the indexer started again");
    let scheduled = took.as_secs() / every.as_secs().max(1) + 1;
    assert!(after.0 > before.0, "listed without a rescan");
    assert!(
        after.0 - before.0 <= scheduled,
        "{} scans in {took:?}, {scheduled} scheduled",
        after.0 - before.0
    );
    // The share as it was, for the tests that count its entries.
    let gone = || svc.index().find_path(VolumeId(V), &[NEW]).is_none();
    wait("the file gone", Duration::from_secs(180), gone);
    svc.stop();
}

/// The share's server, stopped in its tracks for the life of the value.
struct Frozen;

fn signal_server(signal: &str) {
    let sent = Command::new("pkill")
        .args([signal, "-x", "smbd"])
        .status()
        .unwrap();
    assert!(sent.success(), "no smbd runs");
}

impl Frozen {
    fn new() -> Self {
        signal_server("-STOP");
        Self
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        signal_server("-CONT");
    }
}

/// While the share's server does not answer, new files elsewhere are
/// listed, what is known of the share stays, and the service stops.
#[test]
#[ignore = "Linux test VM only, as root, with the share mounted"]
fn a_share_that_does_not_answer_holds_nothing_else_up() {
    let share = Source {
        volume: V + 1,
        drive: fs_network::key_of(CIFS_MOUNT),
        place: CIFS_MOUNT.into(),
        owner: "0".into(),
        ..Source::default()
    };
    let folder = centersearch_tests::test_dir("retest-beside-drive");
    let drive = folder_drive(&folder, "ext4");
    let sources = vec![drive_source(&drive), share];
    let timing = Timing {
        rescan_minute: Duration::from_millis(200),
        ..timing()
    };
    let (svc, _) = start_all("retest-beside", sources, vec![drive], timing);
    listed(&svc, Duration::from_secs(60));
    let known = || {
        let file = ["folder9", "file9-999.txt"];
        svc.index().find_path(VolumeId(V + 1), &file).is_some()
    };
    wait("the share listed", Duration::from_secs(120), known);
    let frozen = Frozen::new();
    // Scans of the share come due and hang.
    thread::sleep(Duration::from_secs(10));
    three_new_files(&svc, &folder, &[], Duration::from_secs(5));
    assert!(known(), "the share's files are gone");
    let start = Instant::now();
    svc.stop();
    println!("stopped: after {:.1} s", start.elapsed().as_secs_f64());
    assert!(start.elapsed() < Duration::from_secs(15));
    drop(frozen);
}

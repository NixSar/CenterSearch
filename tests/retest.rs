//! New files on every reader: through the service, a file made on a
//! source is listed, and no full scan ran for it. A full scan that starts
//! where none is needed is a fault of the reader.
//!
//! Run in the test VMs only, one test at a time, with the installed service
//! stopped. Windows VM, as the system account:
//! fs-ntfs on CS-NTFS, fs-generic on the FAT32 and exFAT test disks,
//! fs-network on `\\127.0.0.1\cs-local` (a share of 1,000 files the test
//! makes and removes). Linux VM, as root:
//! fs-generic on the test folder and on the FAT32 and exFAT
//! test disks, fs-ntfs with fs-generic following on CS-NTFS-LINUX,
//! fs-network on `/mnt/cs-cifs`, where only the scheduled rescans run.

#![cfg(any(windows, target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use fs_generic::{DriveId, DriveInfo, DriveSource, SystemDrives};
use index_store::{VolumeId, VolumeState};
use service::settings::Source;
use service::{Config, Folders, Log, Service, Settings, SettingsFile, Timing};

#[path = "retest_disks.rs"]
mod disks;
#[cfg(target_os = "linux")]
#[path = "retest_linux.rs"]
mod linux;
#[cfg(windows)]
#[path = "retest_windows.rs"]
mod windows;

/// The one source of each test.
const V: u32 = 1;

/// The drives the test gives the service.
struct Drives(Vec<DriveInfo>);

impl DriveSource for Drives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        self.0.clone()
    }
}

/// A drive made up over a folder: the folder scan reads it.
fn folder_drive(root: &Path, file_system: &str) -> DriveInfo {
    DriveInfo {
        root: root.to_path_buf(),
        id: DriveId {
            serial: 7,
            size: 1 << 30,
        },
        file_system: file_system.into(),
        removable: true,
    }
}

/// The system's own record of the drive at `root`.
fn real_drive(root: &Path) -> DriveInfo {
    let plain = |p: &Path| {
        let s = p.display().to_string();
        s.trim_end_matches(['\\', '/']).to_lowercase()
    };
    SystemDrives
        .drives()
        .into_iter()
        .find(|d| plain(&d.root) == plain(root))
        .unwrap_or_else(|| panic!("{} is not among the system's drives", root.display()))
}

/// A whole-drive source for `drive`.
fn drive_source(drive: &DriveInfo) -> Source {
    Source {
        volume: V,
        drive: format!("{}-{}", drive.id.serial, drive.id.size),
        ..Source::default()
    }
}

/// A fresh folder for one test's service data.
fn data_dir(name: &str) -> PathBuf {
    // In the Windows VM next to the test program: E: there is the FAT32
    // test disk, not the host's test folder.
    if cfg!(windows) {
        let dir = Path::new(r"C:\CenterSearch\tests").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    } else {
        centersearch_tests::test_dir(name)
    }
}

/// The service, run inside the test program, with `source` as its one
/// source; and its logs folder.
fn start(name: &str, source: Source, drives: Vec<DriveInfo>, timing: Timing) -> (Service, PathBuf) {
    start_all(name, vec![source], drives, timing)
}

/// As [`start`], with more than one source.
fn start_all(
    name: &str,
    sources: Vec<Source>,
    drives: Vec<DriveInfo>,
    timing: Timing,
) -> (Service, PathBuf) {
    let dir = data_dir(name);
    let folders = Folders::under(&dir.join("data"));
    fs::create_dir_all(&folders.settings).unwrap();
    let (mut file, _) = SettingsFile::load(&folders.settings_file());
    file.settings = Settings {
        next_volume: V + sources.len() as u32,
        sources,
        ..Settings::default()
    };
    file.save().unwrap();
    let channel = if cfg!(windows) {
        format!(r"\\.\pipe\CenterSearch-retest-{}", std::process::id())
    } else {
        dir.join("tray.sock").display().to_string()
    };
    let logs = folders.logs.clone().unwrap();
    let svc = Service::start(Config {
        log: Log::to_folder(&logs),
        folders,
        secure_folders: false,
        channel,
        tray_program: std::env::current_exe().unwrap(),
        drives: Box::new(Drives(drives)),
        timing,
        network: std::sync::Arc::new(service::SystemNetwork),
        access: None,
        on_stop_request: None,
        plugins: service::PluginConfig::default(),
        peers: service::PeerConfig::default(),
    })
    .unwrap();
    (svc, logs)
}

fn timing() -> Timing {
    Timing {
        poll: Duration::from_millis(200),
        network_retry: Duration::from_secs(1),
        ..Timing::default()
    }
}

fn wait(what: &str, limit: Duration, test: impl Fn() -> bool) {
    let start = Instant::now();
    while !test() {
        assert!(start.elapsed() < limit, "{what}: not within {limit:?}");
        thread::sleep(Duration::from_millis(50));
    }
    println!("{what}: after {:.1} s", start.elapsed().as_secs_f64());
}

/// The source's full scans (or full reads) done by its running indexer,
/// and the indexers started for it.
fn counts(svc: &Service) -> (u64, u64) {
    svc.scan_counts().get(&V).copied().unwrap_or_default()
}

/// Waits until the source is listed and its first scan or read is in.
fn listed(svc: &Service, limit: Duration) {
    wait("listed", limit, || {
        svc.index().state(VolumeId(V)) == Some(VolumeState::Online) && counts(svc).0 >= 1
    });
}

/// Makes three files in `folder`, one at a time, and waits for each to be
/// listed under the names `below` of the source's top folder.
fn three_new_files(svc: &Service, folder: &Path, below: &[&str], limit: Duration) {
    for i in 0..3 {
        let name = format!("cs-retest-new-{i}.txt");
        fs::write(folder.join(&name), b"1").unwrap();
        let mut names = below.to_vec();
        names.push(&name);
        let found = || svc.index().find_path(VolumeId(V), &names).is_some();
        wait(&format!("{name} listed"), limit, found);
    }
}

/// fs-generic on a fresh folder of the FAT32 or exFAT test disk.
fn generic_on_test_disk(file_system: &str) {
    let folder = disks::folder_on(file_system, "retest");
    let drive = folder_drive(&folder, file_system);
    let name = format!("retest-{}", file_system.to_lowercase());
    let (svc, _) = start(&name, drive_source(&drive), vec![drive], timing());
    new_files_need_no_scan(&svc, &folder, &[]);
    svc.stop();
}

/// Whether the service's log says the NTFS reader read the source, and
/// does not say the folder scan took its place.
fn ntfs_reader_ran(logs: &Path) -> bool {
    let log = fs::read_to_string(logs.join("service.log")).unwrap_or_default();
    log.contains(": read from the NTFS file table") && !log.contains("NTFS reader not used")
}

/// A reader that follows changes: three new files are listed within 15 s
/// each, and neither a full scan ran nor the indexer started again.
fn new_files_need_no_scan(svc: &Service, folder: &Path, below: &[&str]) {
    listed(svc, Duration::from_secs(120));
    // Whatever the first scan left to do is done.
    thread::sleep(Duration::from_secs(2));
    let before = counts(svc);
    three_new_files(svc, folder, below, Duration::from_secs(15));
    // A scan a new file set off has begun by now; it is counted when it
    // ends, and the source is not online until then.
    thread::sleep(Duration::from_secs(3));
    let online = || svc.index().state(VolumeId(V)) == Some(VolumeState::Online);
    wait("at rest", Duration::from_secs(120), online);
    let after = counts(svc);
    println!("scans and starts before {before:?}, after {after:?}");
    assert_eq!(after, before, "a full scan ran for a new file");
}

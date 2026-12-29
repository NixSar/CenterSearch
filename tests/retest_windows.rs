//! The Windows VM's readers.

use std::process::Command;

use super::*;

/// fs-ntfs: CS-NTFS read from its file table, changes from its journal.
#[test]
#[ignore = "Windows test VM only, as the system account"]
fn ntfs_new_files_need_no_full_read() {
    let root = PathBuf::from(format!(r"{}\", disks::value("Label", "CS-NTFS", "Drive")));
    let below = ["CenterSearch-tests", "retest"];
    let folder = root.join(below[0]).join(below[1]);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let drive = real_drive(&root);
    assert_eq!(drive.file_system, "NTFS");
    let (svc, logs) = start("retest-ntfs", drive_source(&drive), vec![drive], timing());
    new_files_need_no_scan(&svc, &folder, &below);
    assert!(
        ntfs_reader_ran(&logs),
        "the NTFS reader did not read CS-NTFS"
    );
    svc.stop();
}

#[test]
#[ignore = "Windows test VM only, as the system account"]
fn fat32_new_files_need_no_scan() {
    generic_on_test_disk("FAT32");
}

#[test]
#[ignore = "Windows test VM only, as the system account"]
fn exfat_new_files_need_no_scan() {
    generic_on_test_disk("exFAT");
}

const SHARE: &str = r"\\127.0.0.1\cs-local";
const SHARED: &str = r"C:\CenterSearch\test\retest-share";

fn powershell(command: &str) -> bool {
    Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", command])
        .status()
        .is_ok_and(|s| s.success())
}

/// The share `cs-local` of [`SHARED`], for the life of the value.
struct Shared;

impl Shared {
    fn new() -> Self {
        // One left by a run that was cut off.
        let _ = powershell("Remove-SmbShare -Name cs-local -Force -ErrorAction SilentlyContinue");
        let made = format!("New-SmbShare -Name cs-local -Path '{SHARED}' -FullAccess Everyone");
        assert!(powershell(&made), "the share was not made");
        Shared
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = powershell("Remove-SmbShare -Name cs-local -Force");
    }
}

/// fs-network: a share of 1,000 files this machine gives itself, read as
/// the signed-in account; the share reports its changes.
#[test]
#[ignore = "Windows test VM only, as the system account"]
fn network_folder_new_files_need_no_scan() {
    let owner = fs_network::signed_in()
        .into_iter()
        .next()
        .expect("an account signed in (run as the system account)");
    let folder = PathBuf::from(SHARED);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    for i in 0..1000 {
        fs::write(folder.join(format!("file-{i:04}.txt")), b"1").unwrap();
    }
    let _shared = Shared::new();
    let source = Source {
        volume: V,
        drive: fs_network::key_of(SHARE),
        place: SHARE.into(),
        owner,
        ..Source::default()
    };
    let (svc, _) = start("retest-network", source, Vec::new(), timing());
    new_files_need_no_scan(&svc, &folder, &[]);
    svc.stop();
}

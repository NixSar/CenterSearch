//! The default actions that need the system, checked for real: Delete
//! moving files to the bin, the drives that have no bin, and Copy and Cut
//! putting files on the clipboard. They change the user's bin and
//! clipboard, so they are ignored here and run only in the VMs, in the
//! test user's desktop session (`--ignored --test-threads=1`). Their files
//! are made under the test folder only.

use std::path::{Path, PathBuf};

use centersearch_tests::test_dir;
use ui_tray::actions;

/// The spec's test folder: 10,000 files.
const MANY: usize = 10_000;

/// `n` small files in `dir`.
fn make_files(dir: &Path, n: usize) -> Vec<PathBuf> {
    (0..n)
        .map(|i| {
            let p = dir.join(format!("action file {i}.txt"));
            std::fs::write(&p, format!("file {i}\n")).unwrap();
            p
        })
        .collect()
}

#[test]
#[ignore = "moves files to the user's bin; run in the VMs"]
fn delete_moves_the_files_to_the_bin() {
    let dir = test_dir("actions-delete");
    let files = make_files(&dir, MANY);
    assert!(files.iter().all(|p| actions::has_bin(p)));
    actions::to_bin(&files).unwrap();
    for f in &files {
        assert!(!f.exists(), "{} is still there", f.display());
    }
    // Linux: the trash keeps where each came from.
    #[cfg(not(windows))]
    {
        let settings = ui_tray::folders::user_settings().unwrap();
        let home = settings.parent().unwrap().parent().unwrap();
        let info: std::collections::HashSet<String> =
            std::fs::read_dir(home.join(".local/share/Trash/info"))
                .unwrap()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .flat_map(|t| t.lines().map(str::to_owned).collect::<Vec<_>>())
                .filter(|l| l.starts_with("Path="))
                .collect();
        for f in &files {
            let uri_path = ui_tray::actions::openwith::file_uri(&f.to_string_lossy());
            let want = format!("Path={}", uri_path.trim_start_matches("file://"));
            assert!(info.contains(&want), "no trash entry for {}", f.display());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "reads the drives' kinds; run in the VMs"]
fn the_items_on_a_drive_with_no_bin_are_counted() {
    let dir = test_dir("actions-no-bin");
    let items = make_files(&dir, 2);
    // Windows: a file on a network share too.
    #[cfg(windows)]
    let items = [
        items,
        vec![PathBuf::from(r"\\192.168.77.1\cs-share\file.txt")],
    ]
    .concat();
    let (to_bin, permanent) = actions::split_for_delete_here(items);
    assert_eq!(to_bin.len(), 2);
    assert_eq!(permanent.len(), if cfg!(windows) { 1 } else { 0 });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "changes the user's clipboard; run in the VMs"]
fn copy_and_cut_put_the_files_on_the_clipboard() {
    let dir = test_dir("actions-clipboard");
    let files = make_files(&dir, MANY);
    for cut in [false, true] {
        put(&files, cut);
        let (got, moves) = actions::clipboard_files().unwrap();
        assert_eq!(got, files, "cut: {cut}");
        assert_eq!(moves, cut);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn put(files: &[PathBuf], cut: bool) {
    actions::copy_files(files, cut).unwrap();
}

/// Linux: the window starts the tray program again as the clipboard
/// helper; here the helper's own work runs on a thread of the test, which
/// serves the clipboard until the next copy takes it.
#[cfg(not(windows))]
fn put(files: &[PathBuf], cut: bool) {
    let paths: Vec<String> = files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    std::thread::spawn(move || {
        let _ = actions::linux::serve_clipboard(&paths, cut);
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
}

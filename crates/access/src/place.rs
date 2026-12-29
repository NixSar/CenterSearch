//! Which places the service answers for: full paths on this computer's own
//! drives, reached through no link, so nobody can lead it to a server or to
//! a place only the system has.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use fs_generic::{DriveSource, SystemDrives};

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// Whether `path` is written in full, from the top folder of a drive.
pub(crate) fn plain(path: &Path) -> bool {
    use std::path::Prefix;
    let mut parts = path.components();
    let start = match parts.next() {
        Some(Component::Prefix(p)) => {
            let text = p.as_os_str().to_string_lossy();
            let own = match p.kind() {
                Prefix::Disk(_) => true,
                Prefix::Verbatim(name) => {
                    let name = name.to_string_lossy();
                    name.starts_with("Volume{") && name.ends_with('}')
                }
                _ => false,
            };
            own && !text.contains('/') && parts.next() == Some(Component::RootDir)
        }
        Some(Component::RootDir) => cfg!(unix),
        _ => false,
    };
    start && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Refuses a folder the service does not answer for.
pub(crate) fn check_folder(path: &Path) -> io::Result<()> {
    check(path)?;
    fs_generic::drive_id(path).map(drop)
}

/// Refuses a file or folder the service does not answer for, somewhere
/// below `root`.
pub(crate) fn check_below(root: &Path, path: &Path) -> io::Result<()> {
    if !path.starts_with(root) {
        return Err(refused("the file is not in the folder"));
    }
    let folder = path
        .parent()
        .ok_or_else(|| refused("a drive is not a file"))?;
    check_folder(folder)
}

fn check(path: &Path) -> io::Result<()> {
    if !plain(path) {
        return Err(refused("not a full path on a drive of this computer"));
    }
    let mut drives: Option<Vec<PathBuf>> = None;
    let mut at = PathBuf::new();
    for part in path.components() {
        at.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        if fs::symlink_metadata(&at)?.file_type().is_symlink() {
            // On Windows a drive in a folder looks like a link too.
            let tops = drives.get_or_insert_with(|| {
                let drives = SystemDrives.drives();
                drives.into_iter().map(|d| d.root).collect()
            });
            if cfg!(unix) || !tops.contains(&at) {
                return Err(refused("the folder is reached through a link"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn only_full_paths_on_the_computers_own_drives_are_answered_for() {
        for path in ["", "etc", "/etc/../root", "//server/share"] {
            let odd = Path::new(path);
            // Two separators at the start are one on Linux.
            assert_eq!(plain(odd), path == "//server/share", "{path}");
        }
        assert!(check_folder(Path::new("/etc")).is_ok());
        for path in ["/proc", "/proc/self", "/sys/kernel", "/no such folder"] {
            assert!(check_folder(Path::new(path)).is_err(), "{path}");
        }
        assert!(check_below(Path::new("/etc"), Path::new("/etc/passwd")).is_ok());
        assert!(check_below(Path::new("/etc"), Path::new("/usr/bin")).is_err());
        assert!(check_below(Path::new("/"), Path::new("/proc/1/status")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_reached_through_a_link_is_refused() {
        let program = std::env::current_exe().unwrap();
        let link = program.with_file_name(format!("access-link-{}", std::process::id()));
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        assert!(check_folder(&link).is_err());
        assert!(check_folder(&link.join("systemd")).is_err());
        // The link itself is a name like any other.
        let folder = link.parent().unwrap();
        assert!(check_below(folder, &link).is_ok());
        fs::remove_file(&link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn only_full_paths_on_the_computers_own_drives_are_answered_for() {
        for path in [
            r"C:\",
            r"C:\Users",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a",
        ] {
            assert!(plain(Path::new(path)), "{path}");
        }
        for path in [
            r"C:",
            r"C:a",
            r"C:\a\..\b",
            r"\a",
            r"\\server\share\a",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            r"\\?\C:\a",
        ] {
            assert!(!plain(Path::new(path)), "{path}");
        }
    }
}

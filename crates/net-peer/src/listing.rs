//! What is in a folder, told to a paired machine that copies it. No link
//! below the indexed drive or folder is followed.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{MAIN_SEPARATOR_STR, PathBuf, is_separator};
use std::time::{SystemTime, UNIX_EPOCH};

use core_protocol::message::{FileEntry, Timestamp};

/// Part of what is in a folder.
#[derive(Debug)]
pub struct Listed {
    /// The folder itself, open.
    pub folder: File,
    pub entries: Vec<FileEntry>,
    /// Further ones follow the last.
    pub more: bool,
}

/// The names below `root` on the way to `path`; `None` for a path that is
/// not inside it or goes anywhere but down.
pub fn names_below<'a>(root: &str, path: &'a str) -> Option<Vec<&'a str>> {
    let below = path.strip_prefix(root.trim_end_matches(is_separator))?;
    let below = below.strip_prefix(is_separator)?;
    let names: Vec<&str> = below.split(is_separator).collect();
    let down = |name: &&str| {
        // Windows reads these as another name: a stream, or the name without
        // its end, which may be "..".
        let other = cfg!(windows) && (name.contains(':') || name.ends_with([' ', '.']));
        !matches!(*name, "" | "." | "..") && !other
    };
    names.iter().all(down).then_some(names)
}

/// The files and folders in the folder at `path`, inside `root`, in the
/// order of their names: `most` of them at most, from the one after `after`
/// on. Links and what is neither a file nor a folder are left out.
pub fn list(root: &str, path: &str, after: &str, most: usize) -> io::Result<Listed> {
    let names = names_below(root, path).ok_or(ErrorKind::NotFound)?;
    let (way, at) = go(root, &names)?;
    let mut found: Vec<(String, bool, fs::DirEntry)> = Vec::new();
    // The first names only, and one to know of more: a folder may hold
    // millions.
    let first = |found: &mut Vec<(String, bool, fs::DirEntry)>| {
        found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        found.truncate(most + 1);
    };
    for entry in fs::read_dir(at)? {
        let entry = entry?;
        let is_folder = match entry.file_type() {
            Ok(kind) if kind.is_dir() => true,
            Ok(kind) if kind.is_file() => false,
            _ => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.as_str() > after {
            found.push((name, is_folder, entry));
        }
        if found.len() > 2 * (most + 1) {
            first(&mut found);
        }
    }
    first(&mut found);
    let more = found.len() > most;
    found.truncate(most);
    let told = |(name, is_folder, entry)| told(name, is_folder, &entry);
    Ok(Listed {
        folder: way,
        entries: found.into_iter().map(told).collect(),
        more,
    })
}

/// One whose facts are not to be had is named all the same: copying it says
/// why it fails.
fn told(name: String, folder: bool, entry: &fs::DirEntry) -> FileEntry {
    let meta = entry.metadata().ok();
    let time = |t: io::Result<SystemTime>| t.ok().map(seconds);
    FileEntry {
        name,
        folder,
        size: meta.as_ref().filter(|_| !folder).map_or(0, |m| m.len()),
        modified: meta
            .as_ref()
            .and_then(|m| time(m.modified()))
            .unwrap_or(Timestamp(0)),
        created: meta.as_ref().and_then(|m| time(m.created())),
    }
}

fn seconds(at: SystemTime) -> Timestamp {
    Timestamp(match at.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    })
}

/// The folder to put names behind. A drive's keeps its separator: `C:name`
/// is looked for in the current folder of `C:`.
fn top(root: &str) -> PathBuf {
    let trimmed = root.trim_end_matches(is_separator);
    let mut top = PathBuf::from(trimmed);
    if trimmed.is_empty() || (cfg!(windows) && trimmed.ends_with(':')) {
        top.push(MAIN_SEPARATOR_STR);
    }
    top
}

/// The number of the mount an open file is on.
#[cfg(target_os = "linux")]
fn mount_of(file: &File) -> io::Result<u64> {
    use std::os::fd::AsRawFd;
    let facts = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let number = facts.lines().find_map(|l| l.strip_prefix("mnt_id:"));
    let number = number.and_then(|n| n.trim().parse().ok());
    number.ok_or_else(|| ErrorKind::InvalidData.into())
}

/// Whether the file is on the drive that is at `root`, not on another one
/// mounted below: that one is indexed on its own, or not at all.
#[cfg(target_os = "linux")]
pub fn is_on(root: &str, file: &File) -> bool {
    let root = File::open(top(root)).and_then(|root| mount_of(&root));
    root.is_ok_and(|root| mount_of(file).is_ok_and(|mount| mount == root))
}

/// Windows leads to another drive by a link only, and none is followed.
#[cfg(windows)]
pub fn is_on(_root: &str, _file: &File) -> bool {
    true
}

/// Opens every folder from `root` down, each in the one before and on the
/// same drive. The last, open, and where it is read.
#[cfg(target_os = "linux")]
fn go(root: &str, names: &[&str]) -> io::Result<(File, PathBuf)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let open = |at: PathBuf| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(at)
    };
    let place = |dir: &File| PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let mut dir = open(top(root))?;
    let mount = mount_of(&dir)?;
    for name in names {
        dir = open(place(&dir).join(name))?;
        if mount_of(&dir)? != mount {
            return Err(ErrorKind::NotFound.into());
        }
    }
    let at = place(&dir);
    Ok((dir, at))
}

/// Opens every folder from `root` down, so that none can be moved or
/// replaced while the next is opened. The last, open, and its path, which
/// leads to it while it is.
#[cfg(windows)]
fn go(root: &str, names: &[&str]) -> io::Result<(File, PathBuf)> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const REPARSE_POINT: u32 = 0x400;
    let open = |at: &PathBuf| {
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(at)?;
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(io::Error::from(ErrorKind::NotFound));
        }
        Ok(dir)
    };
    let mut at = top(root);
    let mut held = vec![open(&at)?];
    for name in names {
        at.push(name);
        held.push(open(&at)?);
    }
    let last = held.pop().ok_or(ErrorKind::NotFound)?;
    Ok((last, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own.
    fn folder(name: &str) -> PathBuf {
        let name = format!("centersearch-listing-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn text(path: &std::path::Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    fn names(listed: &Listed) -> Vec<&str> {
        listed.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn a_folder_is_told_in_parts_in_the_order_of_the_names() {
        let root = folder("parts");
        let photos = root.join("photos");
        fs::create_dir_all(photos.join("c")).unwrap();
        for name in ["d.txt", "a.txt", "b.txt"] {
            fs::write(photos.join(name), "four").unwrap();
        }
        let part = |after| list(&text(&root), &text(&photos), after, 2).unwrap();
        let first = part("");
        assert_eq!((names(&first), first.more), (vec!["a.txt", "b.txt"], true));
        assert_eq!((first.entries[0].size, first.entries[0].folder), (4, false));
        assert!(first.entries[0].modified.0 > 0);
        drop(first);
        let last = part("b.txt");
        assert_eq!((names(&last), last.more), (vec!["c", "d.txt"], false));
        assert_eq!((last.entries[0].size, last.entries[0].folder), (0, true));
        assert!(part("d.txt").entries.is_empty());
        drop(last);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_path_only_goes_down_from_the_root() {
        let path = |names: &[&str]| names.join(MAIN_SEPARATOR_STR);
        let root = path(&["", "data"]);
        let below = |names: &[&str]| names_below(&root, &path(names)).map(|n| n.len());
        assert_eq!(below(&["", "data", "a", "b"]), Some(2));
        assert_eq!(names_below(&path(&["", ""]), &root), Some(vec!["data"]));
        for names in [
            &["", "data"][..],
            &["", "database", "a"],
            &["", "data", "..", "etc"],
            &["", "data", ".", "a"],
            &["", "data", "", "a"],
            &["", "other", "a"],
        ] {
            assert_eq!(below(names), None, "{names:?}");
        }
        // Windows leaves a space or dot at the end out, and is back at "..".
        #[cfg(windows)]
        for last in ["a:stream", ".. ", "...", "a."] {
            assert_eq!(below(&["", "data", last]), None, "{last:?}");
        }
    }

    #[test]
    fn a_large_folder_is_told_part_by_part_without_a_gap() {
        let root = folder("large");
        let all: Vec<String> = (0..50).map(|n| format!("{n:02}.txt")).collect();
        let many = root.join("many");
        fs::create_dir_all(&many).unwrap();
        for name in all.iter().rev() {
            fs::write(many.join(name), "").unwrap();
        }
        let mut told: Vec<String> = Vec::new();
        loop {
            let after = told.last().cloned().unwrap_or_default();
            let part = list(&text(&root), &text(&many), &after, 3).unwrap();
            assert!(part.entries.len() <= 3);
            told.extend(part.entries.into_iter().map(|e| e.name));
            if !part.more {
                break;
            }
        }
        assert_eq!(told, all);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_drive_below_the_root_is_not_told() {
        assert!(list("/", "/proc", "", 9).is_err());
        let mine = format!("/proc/{}", std::process::id());
        assert!(list("/", &mine, "", 9).is_err());
        assert!(list("/proc", &mine, "", 9).is_ok());
        let there = File::open("/proc/self/status").unwrap();
        assert!(!is_on("/", &there));
        assert!(is_on("/proc", &there));
    }

    #[test]
    fn a_file_or_what_is_gone_is_no_folder() {
        let root = folder("kinds");
        fs::write(root.join("a.txt"), "text").unwrap();
        for name in ["a.txt", "gone"] {
            assert!(list(&text(&root), &text(&root.join(name)), "", 9).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn links_are_neither_told_nor_followed() {
        use std::os::unix::fs::symlink;
        let root = folder("links");
        let (far, near) = (root.join("far"), root.join("near"));
        fs::create_dir_all(far.join("in")).unwrap();
        fs::create_dir_all(&near).unwrap();
        fs::write(near.join("a.txt"), "text").unwrap();
        symlink(&far, near.join("link")).unwrap();
        symlink(near.join("a.txt"), near.join("b.txt")).unwrap();
        let root_text = text(&root);
        let at = |path: PathBuf| list(&root_text, &text(&path), "", 9);
        assert_eq!(names(&at(near.clone()).unwrap()), ["a.txt"]);
        assert!(at(near.join("link")).is_err());
        assert!(at(near.join("link").join("in")).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

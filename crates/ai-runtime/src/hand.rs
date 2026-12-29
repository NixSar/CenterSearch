//! The checks a file passes before a worker gets it, and its opening.
//!
//! A worker gets a file only when it is of a kind it reads, and only when it is a plain file inside a folder the
//! user added, no part of its path below that folder is a link, and it is
//! not over the size limit. The file is opened for reading only.

use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::PathBuf;

use core_protocol::images::MAX_IMAGE_BYTES;

use crate::folders::{ending_of, folder_of, is_separator, name_of};

/// Why a file is not handed to a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Outside,
    NotRead,
    Link,
    NotAFile,
    TooLarge,
    /// It or a folder on the way to it is not there.
    Gone,
    /// The system does not let it, or a folder on the way to it, be opened.
    NoAccess,
    /// It is not on the disk: opening it would download it.
    OnlineOnly,
    InUse,
    /// Any other error of the system.
    Fault,
}

/// Windows' errors that name a cloud file.
#[cfg(windows)]
fn of_cloud_file(code: i32) -> bool {
    matches!(code, 358 | 362..=366 | 374 | 375 | 377..=383 | 386..=398 | 404)
}

impl Refused {
    /// What an error of the system says of a file.
    pub fn of(error: &io::Error) -> Self {
        #[cfg(windows)]
        match error.raw_os_error() {
            Some(code) if of_cloud_file(code) => return Refused::OnlineOnly,
            // Another program has it, or a part of it, for itself.
            Some(32 | 33) => return Refused::InUse,
            _ => {}
        }
        #[cfg(target_os = "linux")]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Refused::Link;
        }
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Refused::Gone,
            io::ErrorKind::PermissionDenied => Refused::NoAccess,
            io::ErrorKind::ResourceBusy | io::ErrorKind::WouldBlock => Refused::InUse,
            _ => Refused::Fault,
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::Outside => "not inside a folder worked on",
            Refused::NotRead => "not a kind of file it reads",
            Refused::Link => "a link",
            Refused::NotAFile => "not a plain file",
            Refused::TooLarge => "too large",
            Refused::Gone => "not there",
            Refused::NoAccess => "no access",
            Refused::OnlineOnly => "only online",
            Refused::InUse => "in use by another program",
            Refused::Fault => "cannot be opened",
        })
    }
}

/// A file opened for a worker.
#[derive(Debug)]
pub struct Handed {
    pub file: File,
    /// The ending of its name, in small letters; empty without one.
    pub extension: String,
    pub size: u64,
}

/// The part of a path below its added folder.
fn below<'a>(path: &'a str, folder: &str) -> &'a str {
    let folder = folder.trim_end_matches(is_separator);
    path.get(folder.len() + 1..).unwrap_or("")
}

/// Whether files with this ending, in small letters, are read.
pub type Reads<'a> = &'a dyn Fn(&str) -> bool;

/// The added folder and the ending of a file that may be opened.
pub fn check<'a>(
    path: &str,
    folders: &'a [String],
    reads: Reads,
) -> Result<(&'a str, String), Refused> {
    let folder = inside(path, folders)?;
    let ending = ending_of(name_of(path)).filter(|ending| reads(ending));
    Ok((folder, ending.ok_or(Refused::NotRead)?))
}

/// The added folder a file of any kind is in.
fn inside<'a>(path: &str, folders: &'a [String]) -> Result<&'a str, Refused> {
    let folder = folder_of(path, folders).ok_or(Refused::Outside)?;
    if below(path, folder)
        .split(is_separator)
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(Refused::Outside);
    }
    Ok(folder)
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Whether the file is only online, as those of cloud drives may be.
#[cfg(windows)]
fn is_online_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
fn is_online_only(_: &Metadata) -> bool {
    false
}

/// Whether the file is there and not only online. It is not opened.
pub fn on_disk(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !is_online_only(&meta))
}

/// The added folder to put names behind. A drive's root keeps its
/// separator: `C:name` is looked for in the current folder of `C:`.
fn top(folder: &str) -> PathBuf {
    let trimmed = folder.trim_end_matches(is_separator);
    let mut top = PathBuf::from(trimmed);
    if trimmed.is_empty() || (cfg!(windows) && trimmed.ends_with(':')) {
        top.push(std::path::MAIN_SEPARATOR_STR);
    }
    top
}

/// Refuses a path with a link below its added folder, or one that does
/// not end in a plain file.
fn walk(path: &str, folder: &str) -> Result<(), Refused> {
    let mut at = top(folder);
    // The added folder itself, replaced by a link since it was added.
    #[cfg(not(windows))]
    if fs::symlink_metadata(&at).is_ok_and(|m| is_link(&m)) {
        return Err(Refused::Link);
    }
    let mut last = None;
    for part in below(path, folder).split(is_separator) {
        at.push(part);
        let meta = fs::symlink_metadata(&at).map_err(|e| Refused::of(&e))?;
        // First: a cloud drive may mark its files as links too.
        if meta.is_file() && is_online_only(&meta) {
            return Err(Refused::OnlineOnly);
        }
        if is_link(&meta) {
            return Err(Refused::Link);
        }
        last = Some(meta);
    }
    match last {
        Some(meta) if meta.is_file() => Ok(()),
        _ => Err(Refused::NotAFile),
    }
}

/// The added folder and every folder below it on the way to the image,
/// opened so that none can be moved, removed or replaced while this is
/// held. A link among them is refused.
#[cfg(windows)]
fn hold_folders(path: &str, folder: &str) -> Result<Vec<File>, Refused> {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let mut at = top(folder);
    let mut parts: Vec<&str> = below(path, folder).split(is_separator).collect();
    parts.pop();
    let mut held = Vec::with_capacity(parts.len() + 1);
    let mut parts = parts.into_iter();
    loop {
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(&at)
            .map_err(|e| Refused::of(&e))?;
        let meta = dir.metadata().map_err(|e| Refused::of(&e))?;
        if is_link(&meta) {
            return Err(Refused::Link);
        }
        if !meta.is_dir() {
            return Err(Refused::NotAFile);
        }
        held.push(dir);
        match parts.next() {
            Some(part) => at.push(part),
            None => return Ok(held),
        }
    }
}

/// Refuses an opened file that is not where its path says: a folder on
/// the way was a link when it was opened.
#[cfg(target_os = "linux")]
fn in_place(file: &File, path: &str, folder: &str) -> Result<(), Refused> {
    use std::os::fd::AsRawFd;
    use std::path::Path;
    let real = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .map_err(|e| Refused::of(&e))?;
    // Links above the added folder are the user's own choice of folder.
    let added = Path::new(folder.trim_end_matches(is_separator));
    let mut expected = match (added.parent(), added.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent)
            .map_err(|e| Refused::of(&e))?
            .join(name),
        _ => PathBuf::from("/"),
    };
    expected.push(below(path, folder));
    if real == expected {
        Ok(())
    } else {
        Err(Refused::Link)
    }
}

/// Opens for reading without following a link in the last part.
pub fn open_no_link(path: &str) -> Result<File, Refused> {
    open_plain(path)
}

fn open_plain(path: &str) -> Result<File, Refused> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(OPEN_REPARSE_POINT);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path).map_err(|e| Refused::of(&e))
}

/// A point in [`open_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The path is checked; the file is not open yet.
    Checked,
    /// The file is open.
    Opened,
}

/// Opens a file for reading, after every check.
pub fn open(path: &str, folders: &[String], reads: Reads) -> Result<Handed, Refused> {
    open_with(path, folders, reads, &mut |_| {})
}

/// [`open`], telling `stage` how far it is: tests change the path there.
pub fn open_with(
    path: &str,
    folders: &[String],
    reads: Reads,
    stage: &mut dyn FnMut(Stage),
) -> Result<Handed, Refused> {
    check(path, folders, reads)?;
    let handed = opened(path, folders, stage)?;
    if handed.size > MAX_IMAGE_BYTES {
        return Err(Refused::TooLarge);
    }
    Ok(handed)
}

/// [`open`] for a file of any size and kind: one that is shown, not worked
/// on.
pub fn open_any_size(path: &str, folders: &[String]) -> Result<Handed, Refused> {
    opened(path, folders, &mut |_| {})
}

fn opened(path: &str, folders: &[String], stage: &mut dyn FnMut(Stage)) -> Result<Handed, Refused> {
    let folder = inside(path, folders)?;
    let extension = ending_of(name_of(path)).unwrap_or_default();
    walk(path, folder)?;
    #[cfg(windows)]
    let _held = hold_folders(path, folder)?;
    stage(Stage::Checked);
    let file = open_plain(path)?;
    stage(Stage::Opened);
    #[cfg(target_os = "linux")]
    in_place(&file, path, folder)?;
    let meta = file.metadata().map_err(|e| Refused::of(&e))?;
    if is_online_only(&meta) {
        return Err(Refused::OnlineOnly);
    }
    if is_link(&meta) {
        return Err(Refused::Link);
    }
    if !meta.is_file() {
        return Err(Refused::NotAFile);
    }
    // Once more, now that the file is open: a folder swapped for a link
    // while it was being opened is refused too.
    walk(path, folder)?;
    Ok(Handed {
        file,
        extension,
        size: meta.len(),
    })
}

#[cfg(test)]
#[path = "hand_tests.rs"]
mod tests;

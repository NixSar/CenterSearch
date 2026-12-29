//! The right-click menu's actions on result rows: Share paths
//! ([`share`]), and the default actions that need the system (clipboard,
//! bin, Open with, Properties), one set of functions for both systems
//! here, done by [`windows`] or `linux`. The calls that can wait on the
//! system are made on a thread of the caller's.

use std::io;
use std::path::{Path, PathBuf};

pub mod custom;
pub mod openwith;
pub mod program;
pub mod share;
pub mod store;

#[cfg(not(windows))]
pub mod linux;
#[cfg(windows)]
pub mod windows;

#[cfg(not(windows))]
use linux as sys;
#[cfg(windows)]
use windows as sys;

/// A program Open with offers: its name as shown, and what starts it (a
/// program class on Windows, a desktop file name on Linux).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub id: String,
}

/// Copy (`cut` false) and Cut: the files on the clipboard.
pub fn copy_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    sys::copy_files(paths, cut)
}

/// Whether Delete can move `path` to the bin; if not, Delete deletes it
/// permanently.
pub fn has_bin(path: &Path) -> bool {
    sys::bin_check()(path)
}

/// Delete's items: those that go to the bin and those on a drive with no
/// bin, which are deleted permanently. An item inside another of the items
/// goes with that one and is left out. `has_bin` is asked for every item
/// kept: an item can be a drive of its own mounted in its folder.
pub fn split_for_delete(
    mut paths: Vec<PathBuf>,
    mut has_bin: impl FnMut(&Path) -> bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    paths.sort();
    paths.dedup();
    let mut kept: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for p in paths {
        // Sorted: an item's own folder among the items comes before it,
        // and the items inside an item follow it with nothing between.
        if kept.last().is_some_and(|top| p.starts_with(top)) {
            continue;
        }
        kept.push(p);
    }
    let (mut to_bin, mut permanent) = (Vec::new(), Vec::new());
    for p in kept {
        if has_bin(&p) {
            to_bin.push(p);
        } else {
            permanent.push(p);
        }
    }
    (to_bin, permanent)
}

/// The most items Delete's question names.
const NAMED: usize = 5;

/// Delete's question for the items going to the bin and those deleted
/// permanently, and the items it names: the permanent ones first, then how
/// many more there are.
pub fn delete_question(to_bin: &[PathBuf], permanent: &[PathBuf]) -> (String, Vec<String>) {
    use crate::format;
    let all = to_bin.len() + permanent.len();
    let items = format::plural(all as u64, "item", "items");
    let question = if permanent.is_empty() {
        format!("Move {items} to the bin?")
    } else if to_bin.is_empty() {
        let on = if all == 1 { "It is" } else { "They are" };
        format!("Delete {items} permanently? {on} on a drive with no bin.")
    } else {
        let are = if permanent.len() == 1 { "is" } else { "are" };
        format!(
            "Move {items} to the bin? {} of these items {are} on a drive with no bin and will \
             be deleted permanently.",
            format::count(permanent.len() as u64)
        )
    };
    let mixed = !permanent.is_empty() && !to_bin.is_empty();
    let mut named: Vec<String> = permanent
        .iter()
        .map(|p| match mixed {
            true => format!("{} (permanently)", p.display()),
            false => p.display().to_string(),
        })
        .chain(to_bin.iter().map(|p| p.display().to_string()))
        .take(NAMED)
        .collect();
    if all > NAMED {
        named.push(format!("and {} more", format::count((all - NAMED) as u64)));
    }
    (question, named)
}

/// Why nothing is done with these items: Windows takes a name with `*` or
/// `?`, or one ending in a dot or a space, for other files' names.
pub fn name_refusal(paths: &[PathBuf]) -> Option<String> {
    #[cfg(windows)]
    return windows::name_refusal(paths);
    #[cfg(not(windows))]
    {
        let _ = paths;
        None
    }
}

/// Why Delete moves none of these items to the bin: on Windows, a path
/// longer than the bin takes.
pub fn bin_refusal(to_bin: &[PathBuf]) -> Option<String> {
    #[cfg(windows)]
    return windows::bin_refusal(to_bin);
    #[cfg(not(windows))]
    {
        let _ = to_bin;
        None
    }
}

/// Delete's items sorted with the system's own check of each drive.
pub fn split_for_delete_here(paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    split_for_delete(paths, sys::bin_check())
}

/// Delete: the items to the bin.
pub fn to_bin(paths: &[PathBuf]) -> io::Result<()> {
    sys::to_bin(paths)
}

/// Delete where there is no bin: files and folders removed for good. An
/// item already gone counts as done.
pub fn delete_permanently(paths: &[PathBuf]) -> io::Result<()> {
    for p in paths {
        let meta = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        // Windows: a link to a folder (symlink or junction) is removed as a
        // folder, without what it points to.
        #[cfg(windows)]
        let dir_link = {
            use std::os::windows::fs::FileTypeExt;
            meta.file_type().is_symlink_dir()
        };
        #[cfg(not(windows))]
        let dir_link = false;
        let removed = if dir_link {
            std::fs::remove_dir(p)
        } else if meta.is_dir() {
            std::fs::remove_dir_all(p)
        } else {
            std::fs::remove_file(p)
        };
        match removed {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Open with's file type of an item: `/` for a folder, a file's lower-case
/// extension (`.txt`), or its whole lower-case name when it has none
/// (`makefile`).
pub fn type_key(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "/".to_owned();
    }
    let lower = name.to_lowercase();
    match Path::new(&lower).extension() {
        Some(e) => format!(".{}", e.to_string_lossy()),
        None => lower,
    }
}

/// Open with: the programs that open every one of the items, each given
/// with whether it is a folder; the system's lists are read once.
pub fn programs_for(items: &[(PathBuf, bool)]) -> Vec<Program> {
    let mut lists = sys::program_lists(items).into_iter();
    let first = lists.next().unwrap_or_default();
    lists.fold(first, |all, list| {
        all.into_iter().filter(|p| list.contains(p)).collect()
    })
}

/// Opens the files with `program`.
pub fn open_with(program: &Program, paths: &[PathBuf]) -> io::Result<()> {
    sys::open_with(program, paths)
}

/// Open with > Other program…: the system's own choice of program, for
/// one file.
pub fn other_program(path: &Path) -> io::Result<()> {
    sys::other_program(path)
}

/// The system's Properties window for the items.
pub fn properties(paths: &[PathBuf]) -> io::Result<()> {
    sys::properties(paths)
}

/// Why Properties does not open for these items, when it does not: on
/// Windows, items of more folders than it opens windows for.
pub fn properties_refusal(paths: &[PathBuf]) -> Option<String> {
    #[cfg(windows)]
    return windows::properties_refusal(paths);
    #[cfg(not(windows))]
    {
        let _ = paths;
        None
    }
}

/// The files on the clipboard and whether a paste moves them, as a file
/// manager reads them (for the tests that check Copy and Cut).
pub fn clipboard_files() -> io::Result<(Vec<PathBuf>, bool)> {
    sys::clipboard_files()
}

/// The user's temp folder: custom actions' list files go there.
pub fn temp_folder() -> io::Result<PathBuf> {
    sys::temp_folder()
}

/// Linux: puts text on the clipboard so that it stays when the window
/// hides, which ends its process. `false`: the window is to do it itself.
pub fn copy_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        let _ = text;
        false
    }
    #[cfg(not(windows))]
    {
        clipboard_available() && linux::copy_text(text).is_ok()
    }
}

/// Whether Copy and Cut can put files on the clipboard.
pub fn clipboard_available() -> bool {
    #[cfg(windows)]
    return true;
    #[cfg(not(windows))]
    return linux::clipboard_available();
}

/// Whether Properties can be shown.
pub fn properties_available() -> bool {
    #[cfg(windows)]
    return true;
    #[cfg(not(windows))]
    return linux::properties_available();
}

/// Linux: asks once, on threads of their own, whether the clipboard and
/// the file manager's Properties window are there. Windows has both.
pub fn probe() {
    #[cfg(not(windows))]
    linux::probe();
}

/// The `clipboard copy|cut|text` helper (Linux): when this program was started
/// as it, serves the clipboard and gives the exit code; otherwise `None`.
pub fn clipboard_helper() -> Option<i32> {
    #[cfg(windows)]
    return None;
    #[cfg(not(windows))]
    return linux::clipboard_helper();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_counts_the_items_on_a_drive_with_no_bin() {
        let p = |s: &str| PathBuf::from(s);
        let paths = vec![
            p("/net/music/a.mp3"),
            p("/home/u/Music"),
            p("/home/u/Music/music.mp3"),
            p("/home/u/Music/x/y.mp3"),
            p("/home/u/Musical.txt"),
            p("/net/music/b.mp3"),
            p("/home/u/Music"),
        ];
        let mut asked = 0;
        let (to_bin, permanent) = split_for_delete(paths, |path| {
            asked += 1;
            !path.starts_with("/net")
        });
        assert_eq!(to_bin, [p("/home/u/Music"), p("/home/u/Musical.txt")]);
        assert_eq!(permanent, [p("/net/music/a.mp3"), p("/net/music/b.mp3")]);
        // Once per item kept.
        assert_eq!(asked, 4);
        let (question, named) = delete_question(&to_bin, &permanent);
        assert_eq!(
            question,
            "Move 4 items to the bin? 2 of these items are on a drive with no bin and will \
             be deleted permanently."
        );
        assert_eq!(
            named,
            [
                "/net/music/a.mp3 (permanently)",
                "/net/music/b.mp3 (permanently)",
                "/home/u/Music",
                "/home/u/Musical.txt"
            ]
        );
    }

    #[test]
    fn delete_names_the_first_items() {
        let files = |n: usize| -> Vec<PathBuf> {
            (0..n).map(|i| PathBuf::from(format!("/a/{i}"))).collect()
        };
        assert_eq!(
            delete_question(&files(1), &[]),
            ("Move 1 item to the bin?".into(), vec!["/a/0".into()])
        );
        assert_eq!(
            delete_question(&[], &files(1)),
            (
                "Delete 1 item permanently? It is on a drive with no bin.".into(),
                vec!["/a/0".into()]
            )
        );
        let (question, named) = delete_question(&files(1200), &[]);
        assert_eq!(question, "Move 1,200 items to the bin?");
        assert_eq!(
            named,
            ["/a/0", "/a/1", "/a/2", "/a/3", "/a/4", "and 1,195 more"]
        );
    }

    #[test]
    fn delete_asks_about_each_item_of_a_folder() {
        let p = |s: &str| PathBuf::from(s);
        // A network folder mounted next to an ordinary folder.
        let paths = vec![p("/mnt/nas"), p("/mnt/notes")];
        let (to_bin, permanent) = split_for_delete(paths, |path| !path.starts_with("/mnt/nas"));
        assert_eq!(to_bin, [p("/mnt/notes")]);
        assert_eq!(permanent, [p("/mnt/nas")]);
    }

    #[test]
    fn open_with_types() {
        assert_eq!(type_key("Song.MP3", false), ".mp3");
        assert_eq!(type_key("Makefile", false), "makefile");
        assert_ne!(type_key("Makefile", false), type_key("README", false));
        assert_eq!(type_key("Music", true), "/");
    }

    #[test]
    fn an_item_already_gone_is_deleted() {
        assert!(delete_permanently(&[PathBuf::from("/no/such/centersearch/item")]).is_ok());
    }
}

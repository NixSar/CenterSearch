//! The files copies are written to until they are whole, kept in a list so
//! that those a crash leaves behind are deleted at the next start.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::user_file;

const START: &str = ".centersearch-";
const ENDING: &str = ".part";

/// The name of an unfinished file.
pub fn name(number: u64) -> String {
    format!("{START}{number:016x}{ENDING}")
}

/// Whether CenterSearch gives such names.
fn is_own(name: &str) -> bool {
    name.strip_prefix(START)
        .and_then(|n| n.strip_suffix(ENDING))
        .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Default, Serialize, Deserialize)]
struct Listed {
    #[serde(default)]
    files: Vec<PathBuf>,
}

/// The list, `copies.toml`. Read and written whole for each change: a
/// window that is gone may still finish a copy beside this one.
#[derive(Debug, Clone)]
pub struct UnfinishedFiles {
    path: PathBuf,
}

impl UnfinishedFiles {
    /// The list in the user's settings folder.
    pub fn of_user() -> io::Result<Self> {
        Ok(Self::at(
            crate::window_file::path()?.with_file_name("copies.toml"),
        ))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// Held while the list is changed. A file of its own: the list is
    /// replaced by each change. Where a drive has no locks, there is none.
    fn lock(&self) -> io::Result<File> {
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))?;
        match lock.lock() {
            Err(e) if e.kind() != io::ErrorKind::Unsupported => Err(e),
            _ => Ok(lock),
        }
    }

    fn change(&self, change: impl FnOnce(&mut Vec<PathBuf>)) -> io::Result<()> {
        let _lock = self.lock()?;
        let read = user_file::load::<Listed>(&self.path, "The list of copies", |_| true);
        if !read.writable {
            return Err(io::Error::other(read.problem.unwrap_or_default()));
        }
        let mut listed = read.value;
        let before = listed.files.clone();
        change(&mut listed.files);
        if listed.files == before {
            return Ok(());
        }
        user_file::save(&self.path, &listed)
    }

    /// Before the file is made.
    pub fn add(&self, file: &Path) -> io::Result<()> {
        self.change(|files| files.push(file.to_owned()))
    }

    /// Once the file is gone or has its own name.
    pub fn remove(&self, file: &Path) {
        // Left in the list, it is looked for at the next start.
        let _ = self.change(|files| files.retain(|f| f != file));
    }

    /// Deletes the listed files no copy writes to any more.
    pub fn clean(&self) {
        let _ = self.change(|files| files.retain(|f| stays(f)));
    }
}

/// Deletes the file if it is one of CenterSearch's own; whether it is to be
/// looked for again.
fn stays(file: &Path) -> bool {
    let own = file
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_own);
    if !own || !file.is_absolute() {
        return false;
    }
    match fs::symlink_metadata(file) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return false,
        // Its drive may be back at the next start.
        Err(_) => return !file.parent().is_some_and(Path::is_dir),
    }
    // Locked while it is written.
    let used =
        File::open(file).is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)));
    used || fs::remove_file(file).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copying::tests::folder;

    #[test]
    fn only_listed_files_of_our_own_that_nobody_writes_are_deleted() {
        let dir = folder("unfinished");
        let list = UnfinishedFiles::at(dir.join("copies.toml"));
        let make = |name: &str| {
            let path = dir.join(name);
            fs::write(&path, "part").unwrap();
            path
        };
        let left = make(&name(1));
        let written = make(&name(2));
        let unlisted = make(&name(3));
        let other = make("plan.txt");
        for file in [&left, &written, &other] {
            list.add(file).unwrap();
        }
        let writer = File::options().write(true).open(&written).unwrap();
        writer.lock().unwrap();

        list.clean();
        assert!(!left.exists());
        assert!(written.exists() && unlisted.exists() && other.exists());

        // Its writer is gone: deleted the next time.
        drop(writer);
        list.clean();
        assert!(!written.exists());
        assert!(unlisted.exists() && other.exists());
    }

    #[test]
    fn a_file_on_a_drive_that_is_away_stays_in_the_list() {
        let dir = folder("unfinished-away");
        let list = UnfinishedFiles::at(dir.join("copies.toml"));
        let away = dir.join("drive");
        let file = away.join(name(1));
        list.add(&file).unwrap();
        list.clean();
        fs::create_dir(&away).unwrap();
        fs::write(&file, "part").unwrap();
        list.clean();
        assert!(!file.exists());
    }

    #[test]
    fn changes_at_the_same_time_are_all_kept() {
        let dir = folder("unfinished-together");
        let list = UnfinishedFiles::at(dir.join("copies.toml"));
        let file = |i: u64| dir.join(name(i));
        std::thread::scope(|s| {
            for i in 0..8 {
                let (list, file) = (&list, &file);
                s.spawn(move || {
                    for n in 0..10 {
                        list.add(&file(i * 100 + n)).unwrap();
                    }
                });
            }
        });
        let read = user_file::load::<Listed>(&list.path, "The list of copies", |_| true);
        assert_eq!(read.value.files.len(), 80);
    }

    #[test]
    fn our_own_names() {
        assert!(is_own(&name(u64::MAX)) && is_own(&name(0)));
        assert!(!is_own(".centersearch-.part"));
        assert!(!is_own("plan.part"));
    }
}

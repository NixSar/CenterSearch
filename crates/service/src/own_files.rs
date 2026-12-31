//! CenterSearch's own files, which are given to nobody: the service's index,
//! keys, settings and logs, the window's settings, history, saved searches
//! and actions, and the key file.

use std::fs;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use crate::{Shared, sys};

/// Where the window and the service keep their files on Windows unless the
/// account's folders were moved: known also for an account that is not signed
/// in, and through a network folder of this computer.
const PLACES: [&str; 2] = [
    r"\AppData\Roaming\CenterSearch\",
    r"\AppData\Local\CenterSearch\",
];

pub(crate) struct OwnFiles {
    /// Folded, each with a separator at its end.
    folders: Vec<Vec<u8>>,
    /// Folded.
    key_file: Option<[Vec<u8>; 2]>,
}

pub(crate) fn of(shared: &Shared) -> OwnFiles {
    let own = &shared.folders;
    let mut folders = vec![own.data.clone(), own.settings.clone()];
    folders.extend(own.logs.clone());
    let key_file = shared.settings().settings.images.key_file.clone();
    folders.extend(sys::window_folder(&shared.user));
    OwnFiles::new(&folders, &key_file)
}

impl OwnFiles {
    fn new(folders: &[PathBuf], key_file: &str) -> Self {
        let both = |path: &Path| [plain(path), plain(&real(path))];
        Self {
            folders: folders
                .iter()
                .flat_map(|folder| both(folder))
                .map(|mut folder| {
                    folder.push(MAIN_SEPARATOR as u8);
                    folder
                })
                .collect(),
            key_file: (!key_file.is_empty()).then(|| both(Path::new(key_file))),
        }
    }

    pub fn holds(&self, path: &Path) -> bool {
        let path = plain(path);
        let in_place = |place: &str| {
            let place = index_store::fold::fold(place);
            path.windows(place.len()).any(|part| part == place)
        };
        self.folders.iter().any(|folder| path.starts_with(folder))
            || self.key_file.iter().flatten().any(|key| *key == path)
            || (cfg!(windows) && PLACES.into_iter().any(in_place))
    }
}

/// Where the path leads once its links are followed; itself when that
/// cannot be told. No other computer is asked.
fn real(path: &Path) -> PathBuf {
    if cfg!(windows) && path.to_string_lossy().starts_with(r"\\") {
        return path.to_owned();
    }
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The path folded, without the prefix Windows puts before a real path.
fn plain(path: &Path) -> Vec<u8> {
    let text = path.to_string_lossy();
    let text = if !cfg!(windows) {
        text.into_owned()
    } else if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
    };
    index_store::fold::fold(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_folders_and_the_key_file_are_known_by_every_path_to_them() {
        let dir = std::env::temp_dir().join(format!("centersearch-own-{}", std::process::id()));
        let own = dir.join("own");
        fs::create_dir_all(&own).unwrap();
        let key = dir.join("key.txt");
        for file in [&key, &own.join("a.json"), &dir.join("own.txt")] {
            fs::write(file, "x").unwrap();
        }
        let files = OwnFiles::new(std::slice::from_ref(&own), &key.to_string_lossy());
        for (file, is_own) in [
            (key.clone(), true),
            (own.join("a.json"), true),
            (dir.join("own.txt"), false),
        ] {
            let real = sys::real_path(&fs::File::open(&file).unwrap()).unwrap();
            assert_eq!(files.holds(&file), is_own, "{file:?}");
            assert_eq!(files.holds(&real), is_own, "{real:?}");
        }
        assert!(!OwnFiles::new(&[own], "").holds(&key));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_files_of_any_account_are_own() {
        let files = OwnFiles::new(&[], "");
        assert!(files.holds(Path::new(
            r"C:\Users\a\AppData\Roaming\centersearch\history.json"
        )));
        assert!(files.holds(Path::new(
            r"\\pc\Users\a\AppData\Local\CenterSearch\peer.key"
        )));
        assert!(!files.holds(Path::new(r"C:\Users\a\AppData\Roaming\Other\history.json")));
        let share = OwnFiles::new(&[PathBuf::from(r"\\nas\home\CenterSearch")], "");
        assert!(share.holds(Path::new(r"\\?\UNC\nas\home\CenterSearch\saved.json")));
    }

    #[test]
    fn this_accounts_window_folder_is_found() {
        let me = channel::current_user().unwrap();
        let folder = sys::window_folder(&me).unwrap();
        assert!(folder.is_absolute());
        let name = folder.file_name().unwrap().to_string_lossy().to_lowercase();
        assert_eq!(name, "centersearch");
    }
}

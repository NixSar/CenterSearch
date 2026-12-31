//! What CenterSearch keeps for an account beside its programs: how large it
//! is, and deleting it.

use std::io::ErrorKind::NotFound;
use std::path::Path;

use crate::Folders;
use crate::images::file_size;

/// What stays unless it is deleted too, with its sizes, for the question of
/// the uninstaller: "the index (1.2 GB), the text read from your files
/// (300 MB)".
pub fn kept(folders: &Folders) -> String {
    let index = file_size(&folders.index_file());
    let text = file_size(&folders.data.join(media_db::FILE))
        + file_size(&folders.data.join(media_db::BAD));
    kept_text(index, text)
}

fn kept_text(index: u64, text: u64) -> String {
    let mut said = "the index".to_owned();
    if index > 0 {
        said = format!("{said} ({})", size(index));
    }
    if text > 0 {
        said = format!("{said}, the text read from your files ({})", size(text));
    }
    said
}

/// In units of 1024, as the window shows sizes.
fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    for unit in ["KB", "MB", "GB"] {
        if value < 1024.0 {
            return if value < 10.0 {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.0} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

/// The window's settings files, and the service's.
const WINDOW: &[&str] = &["window", "actions", "history", "searches", "copies"];
const SERVICE: &[&str] = &["service"];

/// Whether it is one of the files `own` of a settings folder: `window.toml`
/// and so on, one being written, those set aside, and the lock of the list of
/// copies.
fn is_own_file(name: &str, own: &[&str]) -> bool {
    if name == "copies.lock" {
        return own.contains(&"copies");
    }
    own.iter()
        .filter_map(|file| name.strip_prefix(file)?.strip_prefix(".toml"))
        .any(|rest| {
            rest.is_empty()
                || rest == ".new"
                || rest
                    .strip_prefix(".bad")
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Deletes the files `own` in a settings folder. Gives what could not be
/// deleted.
fn delete_own_files(folder: &Path, own: &[&str]) -> Vec<String> {
    let mut left = Vec::new();
    match std::fs::read_dir(folder) {
        Ok(files) => {
            for file in files.flatten() {
                let name = file.file_name();
                if name.to_str().is_some_and(|name| is_own_file(name, own))
                    && let Err(e) = std::fs::remove_file(file.path())
                {
                    left.push(format!("{}: {e}", file.path().display()));
                }
            }
        }
        Err(e) if e.kind() == NotFound => {}
        Err(e) => left.push(format!("{}: {e}", folder.display())),
    }
    left
}

fn delete_folder(folder: &Path) -> Vec<String> {
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != NotFound => vec![format!("{}: {e}", folder.display())],
        _ => Vec::new(),
    }
}

/// Deletes the index, the text and their settings, while no service works.
/// The window's settings stay: saved searches, history, commands. Gives
/// what could not be deleted.
pub fn delete_index(folders: &Folders) -> Vec<String> {
    #[cfg(windows)]
    crate::sys::forget_all_plugins();
    let mut left = delete_own_files(&folders.settings, SERVICE);
    left.extend(delete_folder(&folders.data));
    left.extend(folders.logs.iter().flat_map(|logs| delete_folder(logs)));
    left
}

/// [`delete_index`], and the window's settings too.
pub fn delete_everything(folders: &Folders) -> Vec<String> {
    let mut left = delete_index(folders);
    let user = channel::current_user().unwrap_or_default();
    if let Some(folder) = crate::sys::window_folder(&user) {
        left.extend(delete_window_folder(&folder));
    }
    left
}

/// The window's settings, and their folder when nothing else is in it.
fn delete_window_folder(folder: &Path) -> Vec<String> {
    let left = delete_own_files(folder, WINDOW);
    // One that holds something else stays.
    let _ = std::fs::remove_dir(folder);
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_what_is_there_with_its_size() {
        assert_eq!(
            kept_text(1_288_490_189, 300 << 20),
            "the index (1.2 GB), the text read from your files (300 MB)"
        );
        assert_eq!(kept_text(412 << 20, 0), "the index (412 MB)");
        assert_eq!(kept_text(0, 0), "the index");
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(1024 << 20), "1.0 GB");
        assert_eq!(size(3 << 40), "3.0 TB");
    }

    #[test]
    fn only_centersearchs_own_files_are_deleted_from_a_settings_folder() {
        for own in [
            "window.toml",
            "actions.toml.new",
            "history.toml.bad",
            "searches.toml.bad2",
            "copies.toml",
        ] {
            assert!(is_own_file(own, WINDOW), "{own}");
        }
        for other in [
            "my.key",
            "window.toml.txt",
            "window.toml.bad.key",
            "windows.toml",
            "service.toml",
            "window.lock",
            "toml",
        ] {
            assert!(!is_own_file(other, WINDOW), "{other}");
        }
        assert!(is_own_file("service.toml.bad", SERVICE));
    }

    /// An empty test folder.
    fn test_folder(name: &str) -> std::path::PathBuf {
        let base = test_folders::small();
        let folder = base.join("unit").join("service").join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_settings_folder_goes_unless_it_holds_something_else() {
        let folder = test_folder("removal");
        for name in ["window.toml", "history.toml.bad", "copies.lock", "my.key"] {
            std::fs::write(folder.join(name), "x").unwrap();
        }
        assert_eq!(delete_window_folder(&folder), [""; 0]);
        let left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(left, ["my.key"]);
        std::fs::remove_file(folder.join("my.key")).unwrap();
        assert_eq!(delete_window_folder(&folder), [""; 0]);
        assert!(!folder.exists());
        assert_eq!(delete_window_folder(&folder), [""; 0], "not there");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_cannot_be_deleted_is_told() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = test_folder("removal-open");
        let folder = base.join("CenterSearch");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("history.toml");
        std::fs::write(&file, "x").unwrap();
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let left = delete_window_folder(&folder);
        assert!(
            left.len() == 1 && left[0].contains("history.toml"),
            "{left:?}"
        );
        drop(open);
        assert_eq!(delete_window_folder(&folder), [""; 0]);
        assert!(!folder.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}

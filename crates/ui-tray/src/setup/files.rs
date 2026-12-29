//! The files of an installed CenterSearch: put in place and deleted.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::SETUP;

const APP: &str = ".local/opt/centersearch";
const ENTRY: &str = ".local/share/applications/centersearch.desktop";
const ICON: &str = ".local/share/icons/hicolor/256x256/apps/centersearch.png";

/// Where CenterSearch is installed below the home folder.
pub(super) fn app(home: &Path) -> PathBuf {
    home.join(APP)
}

/// Puts the files `from` in place, with the entry in the applications menu.
pub(super) fn put_files(from: &Path, home: &Path) -> io::Result<()> {
    let app = app(home);
    if from != app {
        for folder in ["preview", "licenses"] {
            gone(fs::remove_dir_all(app.join(folder)))?;
        }
        put_folder(from, &app)?;
        put(&std::env::current_exe()?, &app.join(SETUP))?;
    }
    let entry = fs::read_to_string(app.join("centersearch.desktop"))?;
    let entry = entry.replace("@APP@", &app.display().to_string());
    write(&home.join(ENTRY), entry.as_bytes(), 0o644)?;
    put(&app.join("centersearch.png"), &home.join(ICON))
}

pub(super) fn delete_files(home: &Path) -> io::Result<()> {
    gone(fs::remove_file(home.join(ENTRY)))?;
    gone(fs::remove_file(home.join(ICON)))?;
    gone(fs::remove_dir_all(app(home)))
}

fn gone(done: io::Result<()>) -> io::Result<()> {
    match done {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Copies the files below `from` over those in `to`; others there stay, such
/// as the user's own plugins.
fn put_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let to = to.join(item.file_name());
        match item.file_type()?.is_dir() {
            true => put_folder(&item.path(), &to)?,
            false => put(&item.path(), &to)?,
        }
    }
    Ok(())
}

fn put(from: &Path, to: &Path) -> io::Result<()> {
    let runs = fs::metadata(from)?.permissions().mode() & 0o100 != 0;
    write(to, &fs::read(from)?, if runs { 0o755 } else { 0o644 })
}

/// Written beside its place first, so a program that runs keeps its file.
fn write(to: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let folder = to.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(folder)?;
    let mut name = to.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let new = folder.join(name);
    fs::write(&new, bytes)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
    fs::rename(&new, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_replaced_and_the_users_own_plugins_stay() {
        let base = test_folders::small().join("unit").join("setup");
        let _ = fs::remove_dir_all(&base);
        let (home, from) = (base.join("home"), base.join("files"));
        let file = |path: PathBuf, text: &str, mode| write(&path, text.as_bytes(), mode).unwrap();
        file(from.join("centersearch-service"), "new", 0o755);
        file(from.join("plugins/ocr.csplugin"), "new", 0o644);
        file(from.join("preview/lib.so.2"), "new", 0o644);
        file(from.join("centersearch.png"), "icon", 0o644);
        let entry = "Exec=\"@APP@/centersearch-tray\"\n";
        file(from.join("centersearch.desktop"), entry, 0o644);
        let app = app(&home);
        let service = app.join("centersearch-service");
        file(service.clone(), "old", 0o644);
        file(app.join("plugins/own.csplugin"), "own", 0o644);
        file(app.join("preview/lib.so.1"), "old", 0o644);

        put_files(&from, &home).unwrap();
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        assert_eq!(read(service.clone()), "new");
        let mode = fs::metadata(&service).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(read(app.join("plugins/own.csplugin")), "own");
        assert!(app.join("plugins/ocr.csplugin").exists());
        assert!(!app.join("preview/lib.so.1").exists());
        assert!(app.join(SETUP).exists(), "for removing it later");
        assert_eq!(
            read(home.join(ENTRY)),
            format!("Exec=\"{}/centersearch-tray\"\n", app.display())
        );

        delete_files(&home).unwrap();
        assert!(!app.exists() && !home.join(ENTRY).exists());
        assert!(!home.join(ICON).exists());
        delete_files(&home).unwrap();
    }
}

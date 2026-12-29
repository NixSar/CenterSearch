//! `install` and `uninstall` for the account that runs them. The choice made
//! at the installation is kept in the settings; another one starts with an
//! empty index.

use std::path::Path;

use crate::keystore::{KeyStore, move_keys};
use crate::settings::Loaded;
use crate::{Folders, SettingsFile, removal};

#[cfg(windows)]
use crate::sys::start_windows as start;
#[cfg(not(windows))]
use crate::systemd as start;

/// Said when the choice differs from the one installed and nobody agreed to
/// lose the index.
pub const CHANGES: &str = "This deletes your current index and its settings, and everything will be \
                           indexed again. Add --delete-index to go on.";

/// The choice of the CenterSearch installed for this account; `None`: none
/// is.
pub fn administrator_rights(folders: &Folders) -> Result<Option<bool>, String> {
    let (file, how) = SettingsFile::load(&folders.settings_file());
    match how {
        Loaded::Read => Ok(Some(file.settings.administrator_rights)),
        Loaded::Missing => Ok(None),
        Loaded::Damaged(why) => Err(format!("The settings file could not be read: {why}.")),
    }
}

/// Whether the index has to go before `wanted` is installed.
fn index_goes(folders: &Folders, wanted: bool, delete_index: bool) -> Result<bool, String> {
    let goes = match administrator_rights(folders) {
        Ok(there) => there.is_some_and(|there| there != wanted),
        // Settings nobody can read go with the index, when that was agreed to.
        Err(why) if !delete_index => return Err(why),
        Err(_) => true,
    };
    if goes && !delete_index {
        return Err(CHANGES.into());
    }
    Ok(goes)
}

/// Keeps the choice, and deletes the index first when `goes`.
fn keep_choice(folders: &Folders, wanted: bool, goes: bool) -> Result<(), String> {
    if goes {
        let left = removal::delete_index(folders);
        if !left.is_empty() {
            return Err(format!(
                "The index could not be deleted: {}. Close the programs that use it, then try again.",
                left.join("; ")
            ));
        }
    }
    folders.create(true).map_err(|e| e.to_string())?;
    let (mut file, _) = SettingsFile::load(&folders.settings_file());
    file.settings.administrator_rights = wanted;
    file.save()
        .map_err(|e| format!("The settings could not be saved: {e}. Check the free space on its drive, then try again."))
}

/// Starts this account's service from this program, now and from now on, and
/// the tray app at sign-in. One that is installed already is brought up to
/// date.
pub fn install(administrator_rights: bool, delete_index: bool) -> Result<(), String> {
    let program = channel::current_program().map_err(|e| e.to_string())?;
    let tray = program.with_file_name(if cfg!(windows) {
        "centersearch-tray.exe"
    } else {
        "centersearch-tray"
    });
    for p in [&program, &tray] {
        if !start::plain_path(p) {
            return Err(format!(
                "{} cannot be started at sign-in, because its path contains a character that is not allowed there. Put CenterSearch into another folder.",
                p.display()
            ));
        }
    }
    let folders = Folders::release().map_err(|e| e.to_string())?;
    let goes = index_goes(&folders, administrator_rights, delete_index)?;
    start::stop().map_err(|e| format!("The running CenterSearch service could not be stopped: {e}. Restart the computer, then try again."))?;
    let kept = keep_choice(&folders, administrator_rights, goes);
    // Also after a failure: one that was installed goes on.
    let started = start_from(&program, &tray);
    kept.and(started)
}

fn start_from(program: &Path, tray: &Path) -> Result<(), String> {
    start::add(program, tray).map_err(|e| {
        // Nothing half done stays behind.
        let _ = start::remove();
        format!("The CenterSearch service could not be started: {e}. Restart the computer, then run the installer again.")
    })
}

/// Moves the keys the access service holds to the account's own key store:
/// before a removal that keeps the index and the text, which they open.
pub fn own_keys() -> Result<(), String> {
    let folders = Folders::release().map_err(|e| e.to_string())?;
    let (mut settings, _) = SettingsFile::load(&folders.settings_file());
    let access = std::sync::Arc::new(access::client::Access::here());
    let (own, theirs) = (KeyStore::default(), KeyStore::new(Some(access)));
    move_keys(&own, &theirs, &folders.data, true, &mut settings)
}

/// Stops this account's service and takes it out of the sign-in. With `all`,
/// what CenterSearch keeps for the account goes too.
pub fn uninstall(all: bool) -> Result<(), String> {
    start::stop().map_err(|e| format!("The CenterSearch service could not be stopped: {e}. Restart the computer, then try again."))?;
    start::remove().map_err(|e| format!("The CenterSearch service could not be removed from the sign-in: {e}. Restart the computer, then try again."))?;
    if all {
        let folders = Folders::release().map_err(|e| e.to_string())?;
        let left = removal::delete_everything(&folders);
        if !left.is_empty() {
            return Err(format!("These could not be deleted:\n{}", left.join("\n")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(name: &str) -> Folders {
        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        Folders {
            data: dir.join("data"),
            settings: dir.join("settings"),
            logs: Some(dir.join("logs")),
        }
    }

    #[test]
    fn another_choice_needs_a_yes_and_starts_with_an_empty_index() {
        let folders = folders("another-choice");
        assert_eq!(administrator_rights(&folders), Ok(None));
        assert_eq!(index_goes(&folders, true, false), Ok(false), "a first one");
        keep_choice(&folders, true, false).unwrap();
        assert_eq!(administrator_rights(&folders), Ok(Some(true)));

        std::fs::write(folders.index_file(), "names").unwrap();
        let searches = folders.settings.join("searches.toml");
        std::fs::write(&searches, "saved").unwrap();
        assert_eq!(index_goes(&folders, true, false), Ok(false), "an update");
        assert_eq!(index_goes(&folders, false, false), Err(CHANGES.into()));
        assert!(folders.index_file().exists());

        assert_eq!(index_goes(&folders, false, true), Ok(true));
        keep_choice(&folders, false, true).unwrap();
        assert_eq!(administrator_rights(&folders), Ok(Some(false)));
        assert!(!folders.index_file().exists());
        assert!(searches.exists(), "saved searches stay");
    }

    #[test]
    fn settings_that_cannot_be_read_go_only_after_a_yes() {
        let folders = folders("choice-damaged");
        folders.create(false).unwrap();
        std::fs::write(folders.settings_file(), "not = [settings").unwrap();
        assert!(index_goes(&folders, true, false).is_err());
        assert_eq!(index_goes(&folders, true, true), Ok(true));
        keep_choice(&folders, true, true).unwrap();
        assert_eq!(administrator_rights(&folders), Ok(Some(true)));
    }
}

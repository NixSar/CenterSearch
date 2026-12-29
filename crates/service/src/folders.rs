//! Where the service keeps its files.

use std::io;
use std::path::{Path, PathBuf};

/// The service's folders. A release uses [`Folders::release`]; tests hand
/// in folders of their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    /// The saved index.
    pub data: PathBuf,
    /// `service.toml`.
    pub settings: PathBuf,
    /// Log files. `None`: log lines go to standard error.
    pub logs: Option<PathBuf>,
}

impl Folders {
    /// All three under one folder (logs in `logs` below it).
    pub fn under(dir: &Path) -> Self {
        Self {
            data: dir.to_path_buf(),
            settings: dir.to_path_buf(),
            logs: Some(dir.join("logs")),
        }
    }

    /// Windows: `CenterSearch` in the account's local application data, logs
    /// in `logs` below it.
    #[cfg(windows)]
    pub fn release() -> io::Result<Self> {
        Ok(Self::under(&crate::sys::local_data()?.join("CenterSearch")))
    }

    /// Linux, in the account's home folder: index in
    /// `.local/share/centersearch`, settings in `.config/centersearch`, logs
    /// in `.local/state/centersearch`.
    #[cfg(target_os = "linux")]
    pub fn release() -> io::Result<Self> {
        let user = channel::current_user()?;
        let home = user.parse().ok().and_then(fs_network::home_of);
        let home = home.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "this account has no home folder")
        })?;
        Ok(Self {
            data: home.join(".local/share/centersearch"),
            settings: home.join(".config/centersearch"),
            logs: Some(home.join(".local/state/centersearch")),
        })
    }

    pub fn index_file(&self) -> PathBuf {
        self.data.join("index.csx")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.settings.join("service.toml")
    }

    /// Creates the folders that are missing. With `secure`, as a release
    /// does, they are closed to other accounts.
    pub fn create(&self, secure: bool) -> io::Result<()> {
        for dir in [&self.data, &self.settings].into_iter().chain(&self.logs) {
            if secure {
                crate::sys::own_folder(dir)?;
            } else {
                std::fs::create_dir_all(dir)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logs_of_a_release_have_a_folder_of_their_own() {
        let folders = Folders::release().unwrap();
        let logs = folders.logs.unwrap();
        if cfg!(windows) {
            assert_eq!(logs, folders.data.join("logs"));
        } else {
            assert!(logs.ends_with(".local/state/centersearch"));
            assert!(folders.data.ends_with(".local/share/centersearch"));
            assert!(folders.settings.ends_with(".config/centersearch"));
        }
    }
}

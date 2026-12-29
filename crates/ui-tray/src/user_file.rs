//! Files of the user's in the settings folder that hold a list: read whole,
//! a file that cannot be used is set aside, written whole.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// What was read, a line for Settings when the file could not be read, and
/// whether the file may be written.
pub struct Loaded<T> {
    pub value: T,
    pub problem: Option<String>,
    /// `false` when the file is there but could not be opened or set
    /// aside: it is never written over in this run.
    pub writable: bool,
}

impl<T: Default> Loaded<T> {
    /// Without the user settings folder.
    pub fn nowhere() -> Self {
        Self {
            value: T::default(),
            problem: Some(
                "The folder for your settings was not found, so changes are not saved. Sign out and in again, then start CenterSearch.".into(),
            ),
            writable: false,
        }
    }
}

/// Reads the file. A missing file gives an empty value. A file that is not
/// text or not `usable` is set aside ([`all_set_aside`]) and the value
/// starts empty.
/// A file that cannot be opened is left alone and not written. `what` names
/// it: "The saved searches".
pub fn load<T: DeserializeOwned + Default>(
    path: &Path,
    what: &str,
    usable: impl Fn(&T) -> bool,
) -> Loaded<T> {
    let read = match std::fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                value: T::default(),
                problem: None,
                writable: true,
            };
        }
        Err(e) if e.kind() == io::ErrorKind::InvalidData => None,
        Err(e) => {
            return Loaded {
                value: T::default(),
                problem: Some(format!(
                    "{what} could not be read: {e}. Changes are not saved until \
                     CenterSearch is started again."
                )),
                writable: false,
            };
        }
    };
    if let Some(value) = read
        .and_then(|text| toml::from_str::<T>(&text).ok())
        .filter(usable)
    {
        return Loaded {
            value,
            problem: None,
            writable: true,
        };
    }
    let bad = set_aside(path);
    let kept = std::fs::rename(path, &bad).is_ok();
    Loaded {
        value: T::default(),
        // Not kept aside: never written over.
        writable: kept,
        problem: Some(if kept {
            format!(
                "{what} could not be read because the file is damaged. It was kept as {}, and a new one is used.",
                bad.display()
            )
        } else {
            format!(
                "{what} could not be read because the file {} is damaged. It could not be replaced, so changes are not saved. Delete it, then start CenterSearch again.",
                path.display()
            )
        }),
    }
}

/// Where a file that cannot be used is kept: `….toml.bad`, or, where one
/// set aside earlier is, `….toml.bad2` and so on.
fn set_aside(path: &Path) -> PathBuf {
    let first = path.with_extension("toml.bad");
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| path.with_extension(format!("toml.bad{n}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// The files set aside for the file at `path`.
pub fn all_set_aside(path: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Vec::new();
    };
    let start = format!("{name}.bad");
    let Ok(files) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter(|f| {
            f.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix(&start))
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|f| f.path())
        .collect()
}

/// How long after a failed write the file is written again.
const AGAIN: Duration = Duration::from_secs(5);

/// A write that failed: it is made again after a while, and when the
/// program ends.
#[derive(Debug, Default)]
pub struct Retry(Option<Instant>);

impl Retry {
    /// What the last write gave.
    pub fn wrote(&mut self, done: bool) {
        self.0 = (!done).then(Instant::now);
    }

    /// Whether something is still to be written.
    pub fn waits(&self) -> bool {
        self.0.is_some()
    }

    /// Whether it is time to write it again.
    pub fn due(&self) -> bool {
        self.0.is_some_and(|at| at.elapsed() >= AGAIN)
    }
}

/// Writes the file: to a new file next to it first, then over the old one,
/// so a crash leaves the old file whole. Only the user's account may read
/// it.
pub fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let text = toml::to_string(value).map_err(io::Error::other)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("toml.new");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        // On Windows the settings folder itself is the user's only.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&new)?;
        f.write_all(text.as_bytes())?;
        // On disk before it takes the old file's place, also after a power
        // loss.
        f.sync_all()?;
    }
    std::fs::rename(&new, path)
}

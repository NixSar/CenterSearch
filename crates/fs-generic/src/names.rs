//! Where the names and changes of a folder come from: the file system
//! itself, or another program that may read every folder and answers for it
//! ([`Names`]).

use std::fmt::Debug;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use index_store::NewEntry;
use index_store::ignore::Ignored;
use serde::{Deserialize, Serialize};

use crate::scan::{Bounds, LeftOut, Scan, describe, walk};
use crate::watch::{Event, WatchWay, Watcher};
use crate::{Config, Stats};

/// The top folder of a source, and what is left out of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub root: PathBuf,
    /// Folders not indexed, with everything inside them.
    pub excluded: Vec<PathBuf>,
    /// The list of temporary and system files is left out too.
    pub ignored: bool,
}

/// How a place is watched (see the same names in [`Config`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watching {
    pub buffer_bytes: usize,
    pub relist_every: Duration,
}

/// One file or folder as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// With the keys 0.
    pub entry: NewEntry,
    /// What it holds is listed too.
    pub entered: bool,
}

/// What a watch tells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Report {
    Event(Event),
    /// Every folder is watched now, or why not.
    Placed(Result<(), String>),
    /// Folders the system's watch limit leaves unwatched.
    Unwatched(u64),
    Way(WatchWay),
}

/// Reads folders for programs that may not read them all.
pub trait Names: Send + Sync + Debug {
    /// Lists everything below `dir`, a folder of `place`: keys from 1 on,
    /// 0 standing for `dir`. `found` is told the number of entries so far.
    fn list(
        &self,
        place: &Place,
        dir: &Path,
        found: &dyn Fn(u64),
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<Scan>;

    /// The file or folder at `path`, somewhere below `place`.
    fn look(&self, place: &Place, path: &Path) -> io::Result<Seen>;

    /// Whether the folder `dir` can be read.
    fn readable(&self, dir: &Path) -> bool;

    /// Watches `place` until `stopped` says so; what it sees goes to `tell`.
    fn watch(
        &self,
        place: &Place,
        how: &Watching,
        tell: &mut dyn FnMut(Report),
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()>;
}

impl Place {
    fn left_out(&self, system: &Path) -> LeftOut {
        let ignored = if self.ignored {
            Ignored::new(&self.root, system)
        } else {
            Ignored::default()
        };
        LeftOut::new(&self.excluded, ignored)
    }

    /// [`Names::list`] from the file system itself. `system`: the top folder
    /// of the drive the system is on. The number of entries found so far is
    /// one less than `keys`, which starts at 1.
    pub fn list(&self, system: &Path, dir: &Path, keys: &AtomicU64, stop: Arc<AtomicBool>) -> Scan {
        let bounds = Bounds::of(&self.root).through_no_link().with_stop(stop);
        let mut found = walk(dir, 0, keys, &self.left_out(system), &bounds);
        found.lost |= !bounds.usable();
        found
    }

    /// [`Names::look`] from the file system itself.
    pub fn look(&self, path: &Path) -> io::Result<Seen> {
        look(&Bounds::of(&self.root).through_no_link(), path)
    }

    /// [`Names::watch`] from the file system itself.
    pub fn watch(
        &self,
        system: &Path,
        how: &Watching,
        tell: &mut dyn FnMut(Report),
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let config = Config {
            excluded: self.excluded.clone(),
            ignored: self.left_out(system).ignored,
            relist_every: how.relist_every,
            ..Config::default()
        };
        let stats = Arc::new(Stats::default());
        let (tx, rx) = mpsc::channel();
        let watcher = Watcher::start(&self.root, how.buffer_bytes, tx, &config, stats.clone())?;
        let Some(placed) = watcher.wait_placed(stop) else {
            return Ok(());
        };
        let (mut way, mut unwatched) = (None, 0);
        let mut figures = |tell: &mut dyn FnMut(Report)| {
            let now = stats.watch_way();
            if let Some(w) = now.filter(|_| now != way) {
                way = now;
                tell(Report::Way(w));
            }
            let now = stats.unwatched.load(Ordering::Relaxed);
            if std::mem::replace(&mut unwatched, now) != now {
                tell(Report::Unwatched(now));
            }
        };
        figures(tell);
        tell(Report::Placed(placed));
        while !stop.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => {
                    tell(Report::Event(event));
                    rx.try_iter().for_each(|e| tell(Report::Event(e)));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            figures(tell);
        }
        Ok(())
    }
}

/// The file or folder at `path` as the file system shows it.
fn look(bounds: &Bounds, path: &Path) -> io::Result<Seen> {
    let md = bounds.metadata(path)?;
    let name = path.file_name().and_then(|n| n.to_str());
    let name = name.ok_or(io::ErrorKind::InvalidInput)?;
    Ok(Seen {
        entry: describe(0, 0, name, &md),
        entered: bounds.followable(&md, path),
    })
}

/// The names of one source, for its indexer.
pub(crate) struct Reader {
    pub place: Place,
    pub names: Option<Arc<dyn Names>>,
    pub left_out: LeftOut,
    pub stop: Arc<AtomicBool>,
}

impl Reader {
    /// Lists everything below `dir`, which has the key `parent`, with new
    /// keys from `keys`.
    pub fn list(&self, dir: &Path, parent: u64, keys: &AtomicU64, bounds: &Bounds) -> Scan {
        let Some(names) = &self.names else {
            return walk(dir, parent, keys, &self.left_out, bounds);
        };
        let before = keys.load(Ordering::Relaxed);
        let found = |n: u64| keys.store(before + n, Ordering::Relaxed);
        let stopped = || self.stop.load(Ordering::Relaxed);
        let mut scan = names
            .list(&self.place, dir, &found, &stopped)
            .unwrap_or_else(|_| Scan {
                lost: true,
                ..Scan::default()
            });
        // Its keys start at 1, and at 0 for the folder itself.
        let mut most = 0;
        for e in &mut scan.entries {
            most = most.max(e.key);
            e.key += before - 1;
            e.parent = match e.parent {
                0 => parent,
                key => key + before - 1,
            };
        }
        keys.store(before + most, Ordering::Relaxed);
        scan
    }

    pub fn look(&self, path: &Path, bounds: &Bounds) -> io::Result<Seen> {
        match &self.names {
            Some(names) => names.look(&self.place, path),
            None => look(bounds, path),
        }
    }

    pub fn readable(&self, dir: &Path) -> bool {
        match &self.names {
            Some(names) => names.readable(dir),
            None => fs::read_dir(dir).is_ok(),
        }
    }
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;

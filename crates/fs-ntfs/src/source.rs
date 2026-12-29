//! Where the names and changes of an NTFS drive come from: the drive itself
//! ([`crate::device::Volume`]), for a program allowed to read it, or another
//! program that is allowed to and answers for it.

use std::fmt::Debug;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::device::{self, Volume};
use crate::journal::Changed;
use crate::read::{Table, read_table};
use crate::record::Record;

/// The drive's change journal as it is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalNow {
    pub id: u64,
    /// The first position still held.
    pub first: i64,
    /// The position the next change gets.
    pub next: i64,
}

/// The journal's identity and where reading goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub journal: u64,
    pub next: i64,
}

/// What one read of the journal gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Read {
    /// The records changed (repeats allowed) and where to read on.
    Changes(Vec<Changed>, i64),
    /// The journal no longer holds what follows the position: it was
    /// switched off, deleted, recreated or overwritten past it.
    Untrusted,
}

/// A file record as NTFS holds it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Now {
    /// Not in use: the file is gone.
    Gone,
    /// In use, with the names and size of its extension records.
    Is(Record),
    /// Could not be read; its entries stay as they are.
    Damaged,
}

/// An open NTFS drive. It is closed when the last of it is dropped.
pub trait Source: Send + Sync {
    /// The number of file records in the drive's file table; an error when
    /// the drive cannot be read as NTFS.
    fn files(&self) -> io::Result<u64>;

    /// The record number of the folder `folder`.
    fn number(&self, folder: &Path) -> io::Result<u64>;

    /// The change journal, switched on first when there is none; `true`
    /// with it when it was.
    fn journal(&self) -> io::Result<(JournalNow, bool)>;

    /// The journal's records from `at` on, as far as they go now.
    fn changes(&self, at: Position) -> io::Result<Read>;

    /// The records `numbers`, one answer for each.
    fn records(&self, numbers: &[u64]) -> io::Result<Vec<Now>>;

    /// Every file as its folder's record number and its own, given up with
    /// `ErrorKind::Interrupted` once `stopped` says so.
    fn folders(&self, stopped: &dyn Fn() -> bool) -> io::Result<Vec<(u64, u64)>>;

    /// The whole file table, given up likewise.
    fn table(&self, stopped: &dyn Fn() -> bool) -> io::Result<Table>;
}

/// Opens drives.
pub trait Opener: Send + Sync + Debug {
    /// The drive whose top folder is `root`.
    fn open(&self, root: &Path) -> io::Result<Box<dyn Source>>;
}

/// Opens the drive `root` with `opener`, or itself when there is none.
pub(crate) fn open(opener: Option<&Arc<dyn Opener>>, root: &Path) -> io::Result<Box<dyn Source>> {
    match opener {
        Some(opener) => opener.open(root),
        None => Ok(Box::new(device::open(root)?)),
    }
}

impl Source for Volume {
    fn files(&self) -> io::Result<u64> {
        crate::read::table_len(self)
    }

    fn table(&self, stopped: &dyn Fn() -> bool) -> io::Result<Table> {
        #[cfg(windows)]
        self.flush()?;
        read_table(self, stopped)
    }

    #[cfg(windows)]
    fn number(&self, folder: &Path) -> io::Result<u64> {
        Ok(crate::sys::file_reference(folder)? & crate::record::RECORD_NUMBER)
    }

    #[cfg(windows)]
    fn journal(&self) -> io::Result<(JournalNow, bool)> {
        crate::journal::now_or_new(self)
    }

    #[cfg(windows)]
    fn changes(&self, at: Position) -> io::Result<Read> {
        crate::journal::read(self, at)
    }

    #[cfg(windows)]
    fn records(&self, numbers: &[u64]) -> io::Result<Vec<Now>> {
        let mut records = crate::journal::Records::new(self)?;
        numbers.iter().map(|&n| records.now(n)).collect()
    }

    #[cfg(windows)]
    fn folders(&self, stopped: &dyn Fn() -> bool) -> io::Result<Vec<(u64, u64)>> {
        let mut all = Vec::new();
        device::usn_each(self, stopped, &mut |file, folder, _| {
            all.push((folder, file));
        })?;
        Ok(all)
    }

    #[cfg(not(windows))]
    fn number(&self, _folder: &Path) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(windows))]
    fn journal(&self) -> io::Result<(JournalNow, bool)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(windows))]
    fn changes(&self, _at: Position) -> io::Result<Read> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(windows))]
    fn records(&self, _numbers: &[u64]) -> io::Result<Vec<Now>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(not(windows))]
    fn folders(&self, _stopped: &dyn Fn() -> bool) -> io::Result<Vec<(u64, u64)>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

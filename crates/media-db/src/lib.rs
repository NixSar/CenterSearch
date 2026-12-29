//! The store of what is read from files: their text and the work waiting
//! for each. Everything is compressed and encrypted. It can also hold categories,
//! descriptions and vectors of images; no plugin of CenterSearch makes
//! them.

use std::fmt;
use std::io;

mod blocks;
mod change;
mod convert;
pub mod crypt;
#[cfg(test)]
mod hard_tests;
mod ids;
mod images;
mod old;
mod packed;
#[cfg(test)]
mod probe_tests;
pub mod records;
mod search;
mod store;
#[cfg(test)]
mod testing;
mod words;
mod work;

pub use convert::Report;
pub use core_protocol::message::{CategoryScore, ImageId};
pub use crypt::{Cost, Kind, Secret};
pub use images::{Pass, PassEnd, Texts, under};
pub use records::{
    Area, Image, Line, TagRecord, Task, TextRecord, VectorKind, VectorRecord, Work, WorkState,
};
pub use search::{Hit, TextOf, composed, fold_char, fold_text, normalize};
pub use store::{BAD, FILE, FORMAT, MediaDb, Started};
pub use words::Wanted;
pub use work::Counts;

/// Why a call did nothing.
#[derive(Debug)]
pub enum Error {
    /// No key is held: nothing is read, stored or found.
    Locked,
    /// The record is over a limit; what of it is named.
    Refused(records::Refused),
    /// No image has that number.
    NoImage,
    /// The file was made by a newer CenterSearch.
    Newer,
    /// The file is of an earlier format: its records are made again.
    Older,
    /// The work was ended before it was done.
    Stopped,
    /// The file cannot be read as a media database.
    Unreadable,
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Locked => f.write_str("the stored text is locked"),
            Error::Refused(what) => write!(f, "refused: {what}"),
            Error::NoImage => f.write_str("no such image"),
            Error::Newer => f.write_str("it was made by a newer version of CenterSearch"),
            Error::Older => f.write_str("it was made by an older version of CenterSearch"),
            Error::Stopped => f.write_str("it was stopped"),
            Error::Unreadable => f.write_str("the file that holds it cannot be read"),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The store itself failed, as on a full disk: nothing more is written
    /// before it is opened again.
    pub fn is_store(&self) -> bool {
        matches!(self, Error::Io(_) | Error::Unreadable)
    }

    /// The drive has no room left.
    pub fn is_full(&self) -> bool {
        let Error::Io(e) = self else { return false };
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(e);
        while let Some(e) = cause {
            if let Some(e) = e.downcast_ref::<io::Error>() {
                if matches!(
                    e.kind(),
                    io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
                ) {
                    return true;
                }
                // What it holds is not among its sources.
                cause = e.get_ref().map(|e| e as _);
                continue;
            }
            if let Some(redb::StorageError::Io(e)) = e.downcast_ref() {
                cause = Some(e);
                continue;
            }
            if let Some(redb::Error::Io(e)) = e.downcast_ref() {
                cause = Some(e);
                continue;
            }
            cause = match e.downcast_ref::<redb::CommitError>() {
                Some(redb::CommitError::Storage(e)) => Some(e),
                _ => match e.downcast_ref::<redb::TransactionError>() {
                    Some(redb::TransactionError::Storage(e)) => Some(e),
                    _ => match e.downcast_ref::<redb::TableError>() {
                        Some(redb::TableError::Storage(e)) => Some(e),
                        _ => match e.downcast_ref::<redb::DatabaseError>() {
                            Some(redb::DatabaseError::Storage(e)) => Some(e),
                            _ => match e.downcast_ref::<redb::CompactionError>() {
                                Some(redb::CompactionError::Storage(e)) => Some(e),
                                _ => e.source(),
                            },
                        },
                    },
                },
            };
        }
        false
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

//! Lists the files and folders of an NTFS drive by reading its file table
//! (`$MFT`) in one pass, then keeps the list current from the drive's
//! change journal.
//!
//! - [`record`] reads one file record of the file table.
//! - [`read`] reads the whole file table into index entries.
//! - [`device`] opens a drive's device for reading.
//! - [`read_into`] puts a full read into the index.
//! - [`Indexer`] (Windows) keeps a drive's volume current from its change
//!   journal.
//! - [`Together`] is one full read for several folders of a drive.
//! - [`Source`] is where a drive's names and changes come from.

mod cursor;
pub mod device;
#[cfg(windows)]
mod follow;
mod indexer;
mod journal;
pub mod read;
pub mod record;
mod source;
mod sys;
#[cfg(test)]
mod testing;
mod together;
#[cfg(any(windows, test))]
mod update;

pub use cursor::Cursor;
#[cfg(windows)]
pub use follow::{Config, Indexer, ONCE_MORE, Stats, followable};
pub use indexer::{Report, full_read_of, read_into, usable};
pub use journal::Changed;
pub use read::{File, Table};
pub use source::{JournalNow, Now, Opener, Position, Read, Source};
pub use together::Together;

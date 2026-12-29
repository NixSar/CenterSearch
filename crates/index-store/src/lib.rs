//! The in-memory list of every file and folder CenterSearch knows.
//!
//! - Indexers add, change and remove entries with [`Index::apply`].
//! - The query engine searches with [`Index::search`] on every keystroke.
//! - [`Index::save`] and [`Index::load`] keep it across restarts.
//!
//! Each volume or share is its own section ([`VolumeInfo`]). Within a volume
//! every entry has a key chosen by its indexer, unique per name: a file with
//! several names (NTFS hard links) gets one key per name and is listed once
//! per name.

mod chunk;
pub mod fold;
pub mod ignore;
#[cfg(test)]
mod ignore_tests;
mod index;
mod keys;
mod persist;
mod volume;

pub use index::{EntryFilter, Index, PathFilter, Row, SearchRequest, SearchResult, StopTest};
pub use persist::LoadError;
pub use volume::{
    ApplyReport, Change, EntryView, NewEntry, SortKey, VolumeId, VolumeInfo, VolumeState,
};

/// Longest name accepted, in bytes. NTFS and ext4 names stay far below.
pub const MAX_NAME_BYTES: usize = 4096;
/// Longest volume root accepted, in bytes.
pub const MAX_ROOT_BYTES: usize = 32 * 1024;
/// Longest volume label accepted, in bytes.
pub const MAX_LABEL_BYTES: usize = 4096;
/// Longest indexer cursor accepted, in bytes.
pub const MAX_CURSOR_BYTES: usize = 1 << 20;
/// Volumes in one index, at most.
pub const MAX_VOLUMES: usize = 1 << 16;

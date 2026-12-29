//! Lists a drive's files and folders by scanning its folders, then keeps
//! the list current from the operating system's change reports.
//!
//! Used for FAT, exFAT and USB drives and any file system without its own
//! module, for network shares through fs-network, and for NTFS and Linux
//! drives when their own modules fail.
//!
//! - [`Indexer`] runs one drive: a full scan into the index, then changes
//!   as they are reported, and a fresh scan when reports were lost.
//! - [`scan`] lists a folder and everything below it.
//! - [`DriveMonitor`] notices drives arriving and leaving.
//!
//! Keys are numbered 1, 2, 3, ... per scan; key 0 is the drive's top
//! folder. Every full scan numbers them again, so nothing may rely on them
//! across scans.

mod drives;
mod indexer;
#[cfg(any(target_os = "linux", test))]
mod mounts;
mod names;
mod scan;
mod sys;
mod update;
mod watch;

pub use drives::{
    DriveEvent, DriveId, DriveInfo, DriveMonitor, DriveSource, POLL_EVERY, SystemDrives, drive_id,
    network_mount_id,
};
#[cfg(windows)]
pub use indexer::DeviceNotice;
pub use indexer::{
    CUT_SHORT, CheckFn, Config, FullRead, HookFn, Indexer, MountCheck, REMOVAL, ReadAll, Stats,
    ThreadHook, mark_offline,
};
pub use names::{Names, Place, Report, Seen, Watching};
pub use scan::{Scan, scan};
#[cfg(windows)]
pub use sys::RemovalNotices;
pub use watch::{Event, WatchWay};

/// Key of a drive's top folder.
pub const ROOT_KEY: u64 = 0;

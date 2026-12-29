//! Which drive is which, and which drives are there.
//!
//! A drive is known by its file system's serial number plus its size, so it
//! is recognised again under another drive letter. A reformatted drive gets
//! a new serial number and counts as new.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often [`DriveMonitor::poll`] is meant to be called: drives arriving
/// or leaving are noticed within this time.
pub const POLL_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DriveId {
    pub serial: u64,
    pub size: u64,
}

impl DriveId {
    const TAG: &[u8; 4] = b"FSG1";

    /// Stored as the volume's cursor in the index, so a saved index knows
    /// which drive each volume was.
    pub fn to_cursor(self) -> Vec<u8> {
        let mut out = Self::TAG.to_vec();
        out.extend_from_slice(&self.serial.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        out
    }

    pub fn from_cursor(cursor: &[u8]) -> Option<Self> {
        if cursor.len() != 20 || &cursor[..4] != Self::TAG {
            return None;
        }
        Some(Self {
            serial: u64::from_le_bytes(cursor[4..12].try_into().ok()?),
            size: u64::from_le_bytes(cursor[12..20].try_into().ok()?),
        })
    }
}

/// The identity of the drive holding `path`.
#[cfg(windows)]
pub fn drive_id(path: &Path) -> io::Result<DriveId> {
    let root = crate::sys::volume_root(path)?;
    let (serial, _) = crate::sys::volume_serial(&root)?;
    let size = crate::sys::volume_size(&root)?;
    Ok(DriveId {
        serial: serial as u64,
        size,
    })
}

#[cfg(target_os = "linux")]
pub fn drive_id(path: &Path) -> io::Result<DriveId> {
    use std::os::unix::ffi::OsStrExt;
    let device = crate::sys::device_of(path)?;
    if device.0 != 0 {
        return device_id(device);
    }
    // No device number of its own: the mount list has the device.
    let mounts = crate::sys::mounts()?;
    let path = std::fs::canonicalize(path)?;
    crate::mounts::holding(&mounts, path.as_os_str().as_bytes())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such mount"))
        .and_then(mount_id)
}

#[cfg(target_os = "linux")]
fn device_id(device: (u64, u64)) -> io::Result<DriveId> {
    Ok(DriveId {
        serial: crate::sys::device_serial(device)?,
        size: crate::sys::device_size(device)?,
    })
}

/// The identity of a mounted drive. A btrfs subvolume mounted on its own is
/// a drive of its own.
#[cfg(target_os = "linux")]
fn mount_id(mount: &crate::mounts::Mount) -> io::Result<DriveId> {
    if mount.file_system != "btrfs" {
        return device_id(mount.device);
    }
    let (uuid, size) = crate::sys::btrfs(&mount.source)?;
    let mut name = uuid;
    name.push(0);
    name.extend_from_slice(&mount.subvolume);
    Ok(DriveId {
        serial: crate::sys::fnv(&name),
        size,
    })
}

/// The identity of the network mount holding `path` (Linux), which has no
/// disk behind it: its device number, which a new mount changes; its size
/// counts as 0. On Windows a share is known as a drive ([`drive_id`]).
pub fn network_mount_id(path: &Path) -> io::Result<DriveId> {
    #[cfg(target_os = "linux")]
    {
        let (major, minor) = crate::sys::device_of(path)?;
        Ok(DriveId {
            serial: crate::sys::fnv(format!("dev {major}:{minor}").as_bytes()),
            size: 0,
        })
    }
    #[cfg(not(target_os = "linux"))]
    drive_id(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    /// The drive's top folder: `E:\` or a mount point.
    pub root: PathBuf,
    pub id: DriveId,
    /// As the system names it: `FAT32`, `exFAT`, `NTFS`, `vfat`, `ext4`.
    pub file_system: String,
    pub removable: bool,
}

/// Lists the drives present. The service uses [`SystemDrives`]; tests use a
/// made-up list.
pub trait DriveSource: Send {
    fn drives(&mut self) -> Vec<DriveInfo>;
}

/// So the service can hold either source behind one type.
impl<T: DriveSource + ?Sized> DriveSource for Box<T> {
    fn drives(&mut self) -> Vec<DriveInfo> {
        (**self).drives()
    }
}

/// The drives the system has: on Windows fixed and removable drives with a
/// letter, on Linux mounted file systems backed by a device.
pub struct SystemDrives;

#[cfg(windows)]
impl DriveSource for SystemDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        let mask = crate::sys::logical_drives();
        (0..26u8)
            .filter(|i| mask >> i & 1 == 1)
            .filter_map(|i| {
                let root = PathBuf::from(format!("{}:\\", (b'A' + i) as char));
                let kind = crate::sys::drive_type(&root);
                if kind != crate::sys::DRIVE_FIXED && kind != crate::sys::DRIVE_REMOVABLE {
                    return None;
                }
                let (serial, file_system) = crate::sys::volume_serial(&root).ok()?;
                let size = crate::sys::volume_size(&root).ok()?;
                Some(DriveInfo {
                    id: DriveId {
                        serial: serial as u64,
                        size,
                    },
                    file_system,
                    removable: kind == crate::sys::DRIVE_REMOVABLE,
                    root,
                })
            })
            .collect()
    }
}

#[cfg(target_os = "linux")]
impl DriveSource for SystemDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        use std::os::unix::ffi::OsStringExt;
        let mounts = crate::sys::mounts().unwrap_or_default();
        crate::mounts::of_drives(&mounts)
            .into_iter()
            .filter_map(|m| {
                Some(DriveInfo {
                    root: PathBuf::from(std::ffi::OsString::from_vec(m.point.clone())),
                    id: mount_id(m).ok()?,
                    file_system: m.file_system.clone(),
                    removable: false,
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveEvent {
    Arrived(DriveInfo),
    Left(DriveInfo),
}

/// Compares the drives present with those seen at the last poll.
pub struct DriveMonitor<S: DriveSource> {
    source: S,
    known: Vec<DriveInfo>,
}

impl<S: DriveSource> DriveMonitor<S> {
    /// Starts with no drives known: the first poll reports every drive
    /// present as arrived.
    pub fn new(source: S) -> Self {
        Self {
            source,
            known: Vec::new(),
        }
    }

    /// What changed since the last poll. A drive whose letter changed is
    /// reported as leaving and arriving again.
    pub fn poll(&mut self) -> Vec<DriveEvent> {
        let now = self.source.drives();
        let mut out: Vec<DriveEvent> = self
            .known
            .iter()
            .filter(|d| !now.contains(d))
            .cloned()
            .map(DriveEvent::Left)
            .collect();
        out.extend(
            now.iter()
                .filter(|d| !self.known.contains(d))
                .cloned()
                .map(DriveEvent::Arrived),
        );
        self.known = now;
        out
    }

    pub fn known(&self) -> &[DriveInfo] {
        &self.known
    }
}

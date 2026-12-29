//! Opens the device an NTFS drive lies on, read-only, for [`full_read`].
//!
//! Windows: the volume (`\\.\X:` or `\\?\Volume{...}`), which needs an
//! administrator or the system account, after Windows has written out the
//! changes it holds in memory, which a read from the device does not see
//! until then. Linux: the device under the mount point (from
//! `/proc/self/mounts`), which needs root, after the file system's pending
//! changes are written out, since ntfs3 keeps them in memory until then.
//!
//! [`full_read`]: crate::read::full_read

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use crate::read::Device;

/// A drive's device, open for reading.
pub struct Volume {
    file: File,
    path: PathBuf,
}

impl Volume {
    /// The device read.
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(windows)]
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// Writes out the drive's changes Windows still holds in memory, so a
    /// full read from the device sees them.
    #[cfg(windows)]
    pub(crate) fn flush(&self) -> io::Result<()> {
        crate::sys::flush_volume(&self.path)
    }
}

impl Device for Volume {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut done = 0;
            while done < buf.len() {
                let n = self
                    .file
                    .seek_read(&mut buf[done..], offset + done as u64)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                done += n;
            }
            Ok(())
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_exact_at(buf, offset)
        }
    }
}

/// Opens the device of the drive whose top folder is `root`: on Windows a
/// drive letter (`G:\`) or a volume path (`\\?\Volume{...}\`), on Linux a
/// mount point.
pub fn open(root: &Path) -> io::Result<Volume> {
    let path = device_of(root)?;
    let file = File::open(&path)?;
    let volume = Volume { file, path };
    #[cfg(windows)]
    volume.flush()?;
    Ok(volume)
}

#[cfg(windows)]
fn device_of(root: &Path) -> io::Result<PathBuf> {
    let s = root.to_string_lossy();
    let s = s.trim_end_matches('\\');
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Ok(PathBuf::from(format!(r"\\.\{s}")));
    }
    if s.starts_with(r"\\?\Volume{") && s.ends_with('}') {
        return Ok(PathBuf::from(s));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "not the top folder of a drive",
    ))
}

#[cfg(target_os = "linux")]
fn device_of(root: &Path) -> io::Result<PathBuf> {
    let text = std::fs::read("/proc/self/mounts")?;
    let device = mount_device(&text, root)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no device mounted there"))?;
    crate::sys::sync_file_system(root)?;
    Ok(device)
}

/// The device mounted at `root` in the text of `/proc/self/mounts`; the
/// last mount there wins, as it is the one seen.
#[cfg(any(target_os = "linux", test))]
fn mount_device(text: &[u8], root: &Path) -> Option<PathBuf> {
    let want = root.as_os_str().as_encoded_bytes();
    // Without separators at the end, but for the top folder's own.
    let len = want.iter().rposition(|&b| b != b'/').map_or(1, |i| i + 1);
    let want = want.get(..len)?;
    text.split(|&b| b == b'\n').rev().find_map(|line| {
        let mut parts = line.split(|&b| b == b' ');
        let device = String::from_utf8(unescape(parts.next()?)).ok()?;
        let point = unescape(parts.next()?);
        (point == want && device.starts_with("/dev/")).then(|| PathBuf::from(device))
    })
}

/// Mount lists write a space, tab, new line and backslash as `\` and three
/// octal digits.
#[cfg(any(target_os = "linux", test))]
fn unescape(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Every file of the drive as `FSCTL_ENUM_USN_DATA` lists it: record
/// number, parent record number and one name. Windows' own second listing
/// of the file table, for the tests to compare a full read with.
#[cfg(windows)]
pub fn usn_names(volume: &Volume) -> io::Result<Vec<(u64, u64, String)>> {
    let mut out = Vec::new();
    usn_each(volume, &|| false, &mut |file, parent, name| {
        let units: Vec<u16> = name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        out.push((file, parent, String::from_utf16_lossy(&units)));
    })?;
    Ok(out)
}

/// Gives `found` every file of the drive as [`usn_names`] lists it, the
/// name as UTF-16 bytes; given up with `ErrorKind::Interrupted` once
/// `stopped` says so.
#[cfg(windows)]
pub(crate) fn usn_each(
    volume: &Volume,
    stopped: &dyn Fn() -> bool,
    found: &mut dyn FnMut(u64, u64, &[u8]),
) -> io::Result<()> {
    use crate::record::{RECORD_NUMBER as RECORD, le_bytes};
    let mut buf = vec![0u8; 1 << 16];
    let mut from = 0u64;
    while let Some(n) = crate::sys::enum_usn_data(&volume.file, from, &mut buf)? {
        if stopped() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        let le = |at: usize, len: usize| le_bytes(&buf[at..at + len]);
        if n < 8 {
            break;
        }
        from = le(0, 8);
        let mut at = 8;
        while at + 60 <= n {
            let len = le(at, 4) as usize;
            if len < 60 || at + len > n {
                break;
            }
            let file = le(at + 8, 8) & RECORD;
            let parent = le(at + 16, 8) & RECORD;
            let name_len = le(at + 56, 2) as usize;
            let name_at = at + le(at + 58, 2) as usize;
            if name_at + name_len > at + len {
                break;
            }
            found(file, parent, &buf[name_at..name_at + name_len]);
            at += len;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_under_a_mount_point_is_found() {
        let text = b"\
sysfs /sys sysfs rw 0 0
/dev/sda1 / ext4 rw 0 0
/dev/sdd1 /mnt/\xE8 vfat rw 0 0
/dev/sdd2 /mnt/cs\\040ntfs ntfs3 rw 0 0
/dev/sde1 /media/usb fuseblk rw 0 0
/dev/sdf1 /media/usb fuseblk rw 0 0
";
        assert_eq!(
            mount_device(text, Path::new("/mnt/cs ntfs/")),
            Some(PathBuf::from("/dev/sdd2"))
        );
        assert_eq!(
            mount_device(text, Path::new("/")),
            Some(PathBuf::from("/dev/sda1"))
        );
        // Mounted over: the later mount is the one seen.
        assert_eq!(
            mount_device(text, Path::new("/media/usb")),
            Some(PathBuf::from("/dev/sdf1"))
        );
        assert_eq!(mount_device(text, Path::new("/sys")), None);
        assert_eq!(mount_device(text, Path::new("/mnt")), None);
    }
}

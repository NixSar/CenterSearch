//! Linux: drive numbers, sizes and identifiers from /sys and /dev, the list
//! of mounted drives from /proc; fanotify and folder handles, the only
//! direct system calls.

use std::ffi::{CString, OsStr, OsString, c_int, c_uint};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Major and minor device number of the file system holding `path`.
pub(crate) fn device_of(path: &Path) -> io::Result<(u64, u64)> {
    Ok(numbers(fs::metadata(path)?.dev()))
}

/// The major and minor number in a device number.
fn numbers(dev: u64) -> (u64, u64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major, minor)
}

/// Size of a block device in bytes, from its sector count.
pub(crate) fn device_size((major, minor): (u64, u64)) -> io::Result<u64> {
    sectors(format!("/sys/dev/block/{major}:{minor}/size").as_ref())
}

/// The bytes in the number of sectors the file at `path` holds.
fn sectors(path: &Path) -> io::Result<u64> {
    let text = fs::read_to_string(path)?;
    let sectors: u64 = text
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "device size"))?;
    Ok(sectors * 512)
}

/// The file system's identifier (its UUID) as a number: the device's link
/// in /dev/disk/by-uuid, hashed.
pub(crate) fn device_serial((major, minor): (u64, u64)) -> io::Result<u64> {
    let dev = fs::read_link(format!("/sys/dev/block/{major}:{minor}"))?;
    let name = dev
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "device name"))?
        .to_owned();
    for link in fs::read_dir("/dev/disk/by-uuid")? {
        let link = link?;
        if let Ok(target) = fs::read_link(link.path())
            && target.file_name() == Some(name.as_os_str())
        {
            return Ok(fnv(link.file_name().as_encoded_bytes()));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no file system identifier",
    ))
}

pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Everything mounted.
pub(crate) fn mounts() -> io::Result<Vec<crate::mounts::Mount>> {
    Ok(crate::mounts::parse(&fs::read("/proc/self/mountinfo")?))
}

/// The btrfs file system the device at `source` belongs to: its identifier
/// and the size of all its devices.
pub(crate) fn btrfs(source: &[u8]) -> io::Result<(Vec<u8>, u64)> {
    let missing = || io::Error::new(io::ErrorKind::NotFound, "no such btrfs file system");
    let (major, minor) = numbers(fs::metadata(OsStr::from_bytes(source))?.rdev());
    let device = fs::read_link(format!("/sys/dev/block/{major}:{minor}"))?;
    let name = device.file_name().ok_or_else(missing)?;
    for item in fs::read_dir("/sys/fs/btrfs")? {
        let item = item?;
        let devices = item.path().join("devices");
        if !devices.join(name).exists() {
            continue;
        }
        let mut size = 0;
        for device in fs::read_dir(&devices)? {
            size += sectors(&device?.path().join("size"))?;
        }
        return Ok((item.file_name().into_vec(), size));
    }
    Err(missing())
}

/// Whether `path` is on an exFAT drive.
pub(crate) fn is_exfat(path: &Path) -> io::Result<bool> {
    const EXFAT_SUPER_MAGIC: u64 = 0x2011_BAB0;
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a plain struct of numbers, of which all zeros is a valid one.
    let mut about: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` ends in a NUL; both outlive the call.
    if unsafe { libc::statfs(path.as_ptr(), &mut about) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(about.f_type as u64 == EXFAT_SUPER_MAGIC)
}

/// The folder `below` the folder `top`, opened only to name it: through no
/// link, and into nothing mounted below the top.
pub(crate) fn open_folder(top: &Path, below: &Path) -> io::Result<OwnedFd> {
    let top = open_through(libc::AT_FDCWD, top, 0)?;
    if below.as_os_str().is_empty() {
        return Ok(top);
    }
    let within = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV;
    open_through(top.as_raw_fd(), below, within)
}

fn open_through(at: c_int, path: &Path, within: u64) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a plain struct of numbers, of which all zeros is a valid one.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS | within;
    // SAFETY: `path` ends in a NUL; both outlive the call, which reads as
    // many bytes of `how` as it has; the result is checked.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            at,
            path.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and belongs to nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as c_int) })
}

/// The changes fanotify is asked for: names added, removed, moved (one
/// report with both places), files written, rights changed; for folders
/// too, and for what is inside a marked folder.
const FAN_MASK: u64 = libc::FAN_CREATE
    | libc::FAN_DELETE
    | libc::FAN_RENAME
    | libc::FAN_MODIFY
    | libc::FAN_ATTRIB
    | libc::FAN_ONDIR
    | libc::FAN_EVENT_ON_CHILD;

/// `name_to_handle_at`: a handle that matches the ones fanotify reports,
/// also on file systems that cannot open files by handle (Linux 6.5).
const AT_HANDLE_FID: c_int = 0x200;

/// Bytes of a folder handle at most.
const MAX_HANDLE: usize = libc::MAX_HANDLE_SZ as usize;

/// A fanotify group that reports folders by handle, with names.
pub(crate) struct Fan {
    fd: OwnedFd,
}

/// One fanotify report. A folder is given by its handle (the handle's
/// kind and bytes), with the name in it the change is about ("." for the
/// folder itself).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FanReport {
    /// `FAN_*` bits.
    pub(crate) mask: u64,
    /// Where the change is; for a move, where it was.
    pub(crate) at: Option<(Vec<u8>, OsString)>,
    /// For a move, where it went.
    pub(crate) to: Option<(Vec<u8>, OsString)>,
}

impl Fan {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: flag arguments only; the result is checked.
        let fd = unsafe {
            libc::fanotify_init(
                libc::FAN_CLASS_NOTIF
                    | libc::FAN_CLOEXEC
                    | libc::FAN_NONBLOCK
                    | libc::FAN_REPORT_DFID_NAME,
                (libc::O_RDONLY | libc::O_CLOEXEC) as c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and belongs to nothing else.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    /// Marks the folder `dir` (not followed if it is a link).
    pub(crate) fn mark_folder(&self, dir: &Path) -> io::Result<()> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: the group is open, `path` ends in a NUL and outlives the
        // call; the result is checked.
        let r = unsafe {
            libc::fanotify_mark(
                self.fd.as_raw_fd(),
                libc::FAN_MARK_ADD | libc::FAN_MARK_ONLYDIR | libc::FAN_MARK_DONT_FOLLOW,
                FAN_MASK,
                libc::AT_FDCWD,
                path.as_ptr(),
            )
        };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Takes the mark off the folder `dir`.
    pub(crate) fn unmark_folder(&self, dir: &Path) -> io::Result<()> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: the group is open, `path` ends in a NUL and outlives the
        // call; the result is checked.
        let r = unsafe {
            libc::fanotify_mark(
                self.fd.as_raw_fd(),
                libc::FAN_MARK_REMOVE | libc::FAN_MARK_ONLYDIR | libc::FAN_MARK_DONT_FOLLOW,
                FAN_MASK,
                libc::AT_FDCWD,
                path.as_ptr(),
            )
        };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Marks the whole file system that holds `dir` (root only).
    pub(crate) fn mark_filesystem(&self, dir: &Path) -> io::Result<()> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: the group is open, `path` ends in a NUL and outlives the
        // call; the result is checked.
        let r = unsafe {
            libc::fanotify_mark(
                self.fd.as_raw_fd(),
                libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM,
                FAN_MASK,
                libc::AT_FDCWD,
                path.as_ptr(),
            )
        };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// The reports waiting; `WouldBlock` when there are none.
    pub(crate) fn read(&self, buf: &mut [u8]) -> io::Result<Vec<FanReport>> {
        // SAFETY: `buf` can take `buf.len()` bytes; the result is checked.
        let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(parse_fan(&buf[..n as usize]))
    }
}

/// The reports in `buf`, as fanotify writes them: each a fixed part
/// followed by records. A damaged report ends the reading.
pub(crate) fn parse_fan(buf: &[u8]) -> Vec<FanReport> {
    const HEADER: usize = 4;
    let fixed = size_of::<libc::fanotify_event_metadata>();
    let mut out = Vec::new();
    let mut at = 0;
    while buf.len() - at >= fixed {
        // SAFETY: `fixed` bytes are there; `read_unaligned` needs no
        // alignment, and any bytes make a valid value of this plain struct.
        let m: libc::fanotify_event_metadata =
            unsafe { std::ptr::read_unaligned(buf[at..].as_ptr().cast()) };
        let (len, first) = (m.event_len as usize, m.metadata_len as usize);
        if m.vers != libc::FANOTIFY_METADATA_VERSION
            || first < fixed
            || len < first
            || len > buf.len() - at
        {
            break;
        }
        let mut report = FanReport {
            mask: m.mask,
            ..FanReport::default()
        };
        let end = at + len;
        let mut i = at + first;
        while end - i >= HEADER {
            let (kind, rec_len) = (
                buf[i],
                u16::from_ne_bytes([buf[i + 2], buf[i + 3]]) as usize,
            );
            if rec_len < HEADER || rec_len > end - i {
                break;
            }
            let named = named_folder(&buf[i + HEADER..i + rec_len]);
            match kind {
                libc::FAN_EVENT_INFO_TYPE_DFID_NAME | libc::FAN_EVENT_INFO_TYPE_OLD_DFID_NAME => {
                    report.at = named;
                }
                libc::FAN_EVENT_INFO_TYPE_NEW_DFID_NAME => report.to = named,
                _ => {}
            }
            i += rec_len;
        }
        out.push(report);
        at += len;
    }
    out
}

/// The folder and name of a "folder and name" record, after its header:
/// the file system's id (8 bytes), the handle's length (4), kind (4) and
/// bytes, then the name ending in a NUL.
fn named_folder(rec: &[u8]) -> Option<(Vec<u8>, OsString)> {
    let rest = rec.get(8..)?;
    let len = u32::from_ne_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let end = len.checked_add(8)?;
    let handle = rest.get(4..end)?.to_vec();
    let tail = rest.get(end..)?;
    let name = &tail[..tail.iter().position(|&b| b == 0)?];
    Some((handle, OsString::from_vec(name.to_vec())))
}

/// The handle of the folder at `dir` as fanotify reports it: its kind and
/// bytes.
pub(crate) fn handle_of(dir: &Path) -> io::Result<Vec<u8>> {
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let mut flags = AT_HANDLE_FID;
    loop {
        // A `file_handle`: length, kind, then the bytes; 4-byte aligned.
        let mut handle = [0u32; 2 + MAX_HANDLE / 4];
        handle[0] = MAX_HANDLE as u32;
        let mut mount: c_int = 0;
        // SAFETY: `handle` is a `file_handle` with room for the number of
        // bytes its first field gives; `path` ends in a NUL; both outlive
        // the call; the result is checked.
        let r = unsafe {
            libc::name_to_handle_at(
                libc::AT_FDCWD,
                path.as_ptr(),
                handle.as_mut_ptr().cast(),
                &mut mount,
                flags,
            )
        };
        if r == 0 {
            let len = (handle[0] as usize).min(MAX_HANDLE);
            let bytes: Vec<u8> = handle.iter().flat_map(|w| w.to_ne_bytes()).collect();
            return Ok(bytes[4..8 + len].to_vec());
        }
        let e = io::Error::last_os_error();
        // Before Linux 6.5: the plain handle, the same on file systems
        // that can open files by handle.
        if flags != 0 && e.raw_os_error() == Some(libc::EINVAL) {
            flags = 0;
            continue;
        }
        return Err(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One report as fanotify writes it, with "folder and name" records.
    fn report(mask: u64, records: &[(u8, &[u8], &str)]) -> Vec<u8> {
        let mut recs = Vec::new();
        for (kind, handle, name) in records {
            let mut r = vec![*kind, 0, 0, 0];
            r.extend([9u8; 8]); // the file system's id
            r.extend((handle.len() as u32).to_ne_bytes());
            r.extend(1i32.to_ne_bytes()); // the handle's kind
            r.extend(*handle);
            r.extend(name.as_bytes());
            r.push(0);
            while r.len() % 4 != 0 {
                r.push(0);
            }
            let len = r.len() as u16;
            r[2..4].copy_from_slice(&len.to_ne_bytes());
            recs.extend(r);
        }
        let fixed = size_of::<libc::fanotify_event_metadata>();
        let mut out = Vec::new();
        out.extend(((fixed + recs.len()) as u32).to_ne_bytes());
        out.push(libc::FANOTIFY_METADATA_VERSION);
        out.push(0);
        out.extend((fixed as u16).to_ne_bytes());
        out.extend(mask.to_ne_bytes());
        out.extend((-1i32).to_ne_bytes());
        out.extend(0i32.to_ne_bytes());
        out.extend(recs);
        out
    }

    fn at(handle: &[u8], name: &str) -> Option<(Vec<u8>, OsString)> {
        let mut h = 1i32.to_ne_bytes().to_vec();
        h.extend(handle);
        Some((h, name.into()))
    }

    #[test]
    fn reports_are_read_with_their_folders_and_names() {
        let mut buf = report(
            libc::FAN_CREATE,
            &[(
                libc::FAN_EVENT_INFO_TYPE_DFID_NAME,
                &[1, 2, 3, 4, 5, 6, 7, 8],
                "new.txt",
            )],
        );
        buf.extend(report(
            libc::FAN_RENAME | libc::FAN_ONDIR,
            &[
                (libc::FAN_EVENT_INFO_TYPE_OLD_DFID_NAME, &[1; 8], "old"),
                (
                    libc::FAN_EVENT_INFO_TYPE_NEW_DFID_NAME,
                    &[2; 12],
                    "\u{E9}pi",
                ),
            ],
        ));
        buf.extend(report(libc::FAN_Q_OVERFLOW, &[]));
        assert_eq!(
            parse_fan(&buf),
            [
                FanReport {
                    mask: libc::FAN_CREATE,
                    at: at(&[1, 2, 3, 4, 5, 6, 7, 8], "new.txt"),
                    to: None,
                },
                FanReport {
                    mask: libc::FAN_RENAME | libc::FAN_ONDIR,
                    at: at(&[1; 8], "old"),
                    to: at(&[2; 12], "\u{E9}pi"),
                },
                FanReport {
                    mask: libc::FAN_Q_OVERFLOW,
                    at: None,
                    to: None,
                },
            ]
        );
    }

    #[test]
    fn damaged_reports_stop_cleanly() {
        let good = report(
            libc::FAN_DELETE,
            &[(libc::FAN_EVENT_INFO_TYPE_DFID_NAME, &[7; 8], "x")],
        );
        // Cut short.
        let mut buf = good.clone();
        buf.extend(&good[..good.len() - 3]);
        assert_eq!(parse_fan(&buf).len(), 1);
        // A record longer than its report: the report is kept, without it.
        let mut bad = good.clone();
        let rec = size_of::<libc::fanotify_event_metadata>();
        bad[rec + 2..rec + 4].copy_from_slice(&500u16.to_ne_bytes());
        assert_eq!(
            parse_fan(&bad),
            [FanReport {
                mask: libc::FAN_DELETE,
                at: None,
                to: None,
            }]
        );
        // A name without its end: no folder and name.
        let mut open_name = good.clone();
        let n = open_name.len();
        open_name[n - 3..].fill(b'y');
        assert_eq!(parse_fan(&open_name)[0].at, None);
    }
}

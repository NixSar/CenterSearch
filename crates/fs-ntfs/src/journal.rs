//! The drive's change journal (USN journal) and the records it names, read
//! again as NTFS holds them now.
//!
//! Each journal record names one file by its file reference; only the
//! record number is used, since the file is read again whatever the
//! change was.

#[cfg(windows)]
use std::io;

#[cfg(windows)]
use crate::device::Volume;
#[cfg(windows)]
use crate::read::{Device, Geometry};
#[cfg(any(windows, test))]
use crate::record::{self, RECORD_NUMBER};
#[cfg(windows)]
use crate::source::{JournalNow, Now, Position, Read};
use serde::{Deserialize, Serialize};

/// One journal record: the file changed and the folder holding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changed {
    pub file: u64,
    pub parent: u64,
    /// The file was made (`USN_REASON_FILE_CREATE`) where it is. Reasons
    /// add up while a file is open: one made elsewhere and moved here says
    /// both and does not count.
    pub created: bool,
    /// A name was added to it or taken from it
    /// (`USN_REASON_HARD_LINK_CHANGE`); `parent` may be the folder of
    /// another of its names.
    pub linked: bool,
}

#[cfg(any(windows, test))]
const FILE_CREATE: u64 = 0x100;
#[cfg(any(windows, test))]
const RENAME_NEW_NAME: u64 = 0x2000;
#[cfg(any(windows, test))]
const HARD_LINK_CHANGE: u64 = 0x1_0000;

/// The journal records in `buf` as `FSCTL_READ_USN_JOURNAL` wrote them
/// (the next position, then records), with the next position. Records of
/// a version other than 2 or 3 are passed over.
#[cfg(any(windows, test))]
pub(crate) fn changed_records(buf: &[u8]) -> (i64, Vec<Changed>) {
    let le = |at: usize, len: usize| record::le_bytes(&buf[at..at + len]);
    if buf.len() < 8 {
        return (0, Vec::new());
    }
    let next = le(0, 8) as i64;
    let mut out = Vec::new();
    let mut at = 8;
    while at + 8 <= buf.len() {
        let len = le(at, 4) as usize;
        if len < 8 || at + len > buf.len() {
            break;
        }
        // Version 3's file references are 128 bits, of which NTFS uses
        // the low 64.
        let (parent, reason) = match le(at + 4, 2) {
            2 => (16, 40),
            3 => (24, 56),
            _ => (0, 0),
        };
        if parent != 0 && len >= reason + 4 {
            let why = le(at + reason, 4);
            out.push(Changed {
                file: le(at + 8, 8) & RECORD_NUMBER,
                parent: le(at + parent, 8) & RECORD_NUMBER,
                created: why & (FILE_CREATE | RENAME_NEW_NAME) == FILE_CREATE,
                linked: why & HARD_LINK_CHANGE != 0,
            });
        }
        at += len;
    }
    (next, out)
}

/// The journal of `volume` as it is now; `None` when it has none.
#[cfg(windows)]
pub(crate) fn now(volume: &Volume) -> io::Result<Option<JournalNow>> {
    use windows_sys::Win32::Foundation::{
        ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_NOT_ACTIVE,
    };
    match crate::sys::query_usn_journal(volume.file()) {
        Ok((id, first, next)) => Ok(Some(JournalNow { id, first, next })),
        Err(e)
            if matches!(
                e.raw_os_error().map(|c| c as u32),
                Some(ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS)
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Size of a journal fs-ntfs switches on, and how much it grows by.
#[cfg(windows)]
pub(crate) const NEW_JOURNAL: (u64, u64) = (32 << 20, 8 << 20);

/// The journal of `volume`, switched on first when it has none; `true`
/// with it when it was.
#[cfg(windows)]
pub(crate) fn now_or_new(volume: &Volume) -> io::Result<(JournalNow, bool)> {
    use windows_sys::Win32::Foundation::ERROR_JOURNAL_DELETE_IN_PROGRESS;
    if let Some(j) = now(volume)? {
        return Ok((j, false));
    }
    // A journal being deleted cannot be made again until it is gone.
    let mut tries = 0;
    loop {
        match crate::sys::create_usn_journal(volume.file(), NEW_JOURNAL.0, NEW_JOURNAL.1) {
            Err(e)
                if e.raw_os_error() == Some(ERROR_JOURNAL_DELETE_IN_PROGRESS as i32)
                    && tries < 120 =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            other => break other?,
        }
    }
    let j = now(volume)?
        .ok_or_else(|| io::Error::other("the change journal switched on cannot be read"))?;
    Ok((j, true))
}

/// How many journal records one read gives at most, but for the last piece.
#[cfg(windows)]
const MOST: usize = 50_000;

/// The journal's records from `at` on, as far as they go now, or [`MOST`].
#[cfg(windows)]
pub(crate) fn read(volume: &Volume, at: Position) -> io::Result<Read> {
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_PARAMETER, ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED,
        ERROR_JOURNAL_NOT_ACTIVE,
    };
    let mut buf = vec![0u8; 1 << 16];
    let mut records = Vec::new();
    let mut next = at.next;
    loop {
        let n = match crate::sys::read_usn_journal(volume.file(), at.journal, next, &mut buf) {
            Ok(n) => n,
            Err(e) => {
                return match e.raw_os_error().map(|c| c as u32) {
                    Some(ERROR_JOURNAL_ENTRY_DELETED) => Ok(Read::Untrusted),
                    Some(ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS) => {
                        Ok(Read::Untrusted)
                    }
                    // A journal id that no longer matches.
                    Some(ERROR_INVALID_PARAMETER) => Ok(Read::Untrusted),
                    _ => Err(e),
                };
            }
        };
        let (after, more) = changed_records(&buf[..n]);
        if more.is_empty() || after <= next {
            return Ok(Read::Changes(records, after.max(next)));
        }
        records.extend(more);
        next = after;
        if records.len() >= MOST {
            return Ok(Read::Changes(records, next));
        }
    }
}

/// Reads file records as NTFS holds them now.
#[cfg(windows)]
pub(crate) struct Records<'a> {
    volume: &'a Volume,
    geometry: Geometry,
    buf: Vec<u8>,
}

/// The attribute list read from outside its record is not trusted beyond
/// this size.
#[cfg(windows)]
const MAX_LIST: u64 = 16 << 20;

#[cfg(windows)]
impl<'a> Records<'a> {
    pub(crate) fn new(volume: &'a Volume) -> io::Result<Self> {
        let mut boot = vec![0u8; 4096];
        volume.read_at(0, &mut boot)?;
        let geometry = crate::read::geometry(&boot)?;
        Ok(Self {
            volume,
            geometry,
            buf: vec![0u8; 12 + geometry.record],
        })
    }

    /// Record `n`'s bytes, with its sector checks undone, when it is the
    /// record answered; `None` when it is not in use (NTFS answered with
    /// an earlier record).
    fn raw(&mut self, n: u64) -> io::Result<Option<Result<Vec<u8>, record::Damaged>>> {
        let got = crate::sys::ntfs_file_record(self.volume.file(), n, &mut self.buf)?;
        if got < 12 {
            return Ok(Some(Err(record::Damaged::Layout)));
        }
        if record::le_bytes(&self.buf[0..8]) & RECORD_NUMBER != n {
            return Ok(None);
        }
        let len = (record::le_bytes(&self.buf[8..12]) as usize).min(got - 12);
        let raw = &self.buf[12..12 + len];
        // NTFS answers from its memory, where the record's sector checks
        // are already undone; one read from the disk still has them.
        let mut bytes = raw.to_vec();
        if record::fix_up(&mut bytes).is_err() {
            bytes.copy_from_slice(raw);
        }
        Ok(Some(Ok(bytes)))
    }

    /// Record `n` as NTFS holds it now, with the names and size held in
    /// its extension records.
    pub(crate) fn now(&mut self, n: u64) -> io::Result<Now> {
        let bytes = match self.raw(n)? {
            None => return Ok(Now::Gone),
            Some(Err(_)) => return Ok(Now::Damaged),
            Some(Ok(b)) => b,
        };
        let mut r = match record::parse(&bytes, n) {
            Ok(Some(r)) if r.base == 0 => r,
            // Not in use, or a part of another file.
            Ok(_) => return Ok(Now::Gone),
            Err(_) => return Ok(Now::Damaged),
        };
        let others = match record::extension_records(&bytes, n) {
            Ok(Some(list)) => list,
            Ok(None) => match self.outside_list(&bytes, n)? {
                Some(list) => list,
                None => return Ok(Now::Damaged),
            },
            Err(_) => return Ok(Now::Damaged),
        };
        for e in others {
            let Some(Ok(part)) = self.raw(e)? else {
                continue;
            };
            if let Ok(Some(p)) = record::parse(&part, e)
                && p.base == n
            {
                r.names.extend(p.names);
                r.size = r.size.or(p.size);
                r.standard = r.standard.or(p.standard);
            }
        }
        Ok(Now::Is(r))
    }

    /// The records named by an attribute list held outside record `n`.
    fn outside_list(&self, bytes: &[u8], n: u64) -> io::Result<Option<Vec<u64>>> {
        let Ok(Some((size, runs))) = record::attribute_list_runs(bytes) else {
            return Ok(None);
        };
        if size > MAX_LIST {
            return Ok(None);
        }
        let cluster = self.geometry.cluster;
        let mut list = Vec::new();
        for run in runs {
            let Some(lcn) = run.lcn else {
                return Ok(None);
            };
            // Only as much as the list still lacks, whatever the run
            // claims.
            let want = (size - list.len() as u64).div_ceil(cluster);
            let Some((offset, len)) = lcn
                .checked_mul(cluster)
                .zip(run.clusters.min(want).checked_mul(cluster))
            else {
                return Ok(None);
            };
            let mut part = vec![0u8; len as usize];
            self.volume.read_at(offset, &mut part)?;
            list.extend(part);
            if list.len() as u64 >= size {
                break;
            }
        }
        if (list.len() as u64) < size {
            return Ok(None);
        }
        list.truncate(size as usize);
        Ok(record::list_records(&list, n).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2(file: u64, parent: u64, reason: u32) -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0..4].copy_from_slice(&64u32.to_le_bytes());
        r[4..6].copy_from_slice(&2u16.to_le_bytes());
        r[8..16].copy_from_slice(&file.to_le_bytes());
        r[16..24].copy_from_slice(&parent.to_le_bytes());
        r[40..44].copy_from_slice(&reason.to_le_bytes());
        r
    }

    fn changed(file: u64, parent: u64, created: bool) -> Changed {
        Changed {
            file,
            parent,
            created,
            linked: false,
        }
    }

    #[test]
    fn journal_records_name_their_files_and_folders() {
        let mut buf = 5000i64.to_le_bytes().to_vec();
        buf.extend(v2(40 | 3 << 48, 30 | 1 << 48, 0x100));
        let mut v3 = vec![0u8; 80];
        v3[0..4].copy_from_slice(&80u32.to_le_bytes());
        v3[4..6].copy_from_slice(&3u16.to_le_bytes());
        v3[8..16].copy_from_slice(&41u64.to_le_bytes());
        v3[24..32].copy_from_slice(&5u64.to_le_bytes());
        v3[56..60].copy_from_slice(&0x2000u32.to_le_bytes());
        buf.extend(v3);
        let mut v4 = v2(42, 5, 0);
        v4[4] = 4;
        buf.extend(v4);
        buf.extend(v2(43, 41, 0x200));
        buf.extend(v2(44, 41, 0x8001_0000));
        // Made elsewhere and moved here while still open.
        buf.extend(v2(45, 41, 0x2100));
        assert_eq!(
            changed_records(&buf),
            (
                5000,
                vec![
                    changed(40, 30, true),
                    changed(41, 5, false),
                    changed(43, 41, false),
                    Changed {
                        linked: true,
                        ..changed(44, 41, false)
                    },
                    changed(45, 41, false),
                ]
            )
        );
        // A record cut short ends the list.
        let mut cut = 7i64.to_le_bytes().to_vec();
        cut.extend(v2(44, 5, 0));
        cut.extend(&v2(45, 5, 0)[..30]);
        assert_eq!(changed_records(&cut), (7, vec![changed(44, 5, false)]));
        assert_eq!(changed_records(&[]), (0, vec![]));
    }
}

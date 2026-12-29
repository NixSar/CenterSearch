//! Where an NTFS drive's indexer stopped, saved with the index as the
//! volume's cursor: which drive it was, which change journal, and the
//! journal position up to which the index holds the drive's changes.

use fs_generic::DriveId;

#[cfg(any(windows, test))]
use crate::source::JournalNow;

/// One volume's saved place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub drive: DriveId,
    /// The change journal's id.
    pub journal: u64,
    /// The next journal position to read.
    pub next: i64,
}

impl Cursor {
    const TAG: &[u8; 4] = b"FSN1";
    const LEN: usize = 4 + 8 * 4;

    pub fn to_bytes(self) -> Vec<u8> {
        let mut out = Self::TAG.to_vec();
        out.extend_from_slice(&self.drive.serial.to_le_bytes());
        out.extend_from_slice(&self.drive.size.to_le_bytes());
        out.extend_from_slice(&self.journal.to_le_bytes());
        out.extend_from_slice(&self.next.to_le_bytes());
        out
    }

    /// `None` for anything but a cursor written by [`Cursor::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::LEN || &bytes[..4] != Self::TAG {
            return None;
        }
        let word = |i: usize| -> Option<[u8; 8]> { bytes[4 + 8 * i..12 + 8 * i].try_into().ok() };
        Some(Self {
            drive: DriveId {
                serial: u64::from_le_bytes(word(0)?),
                size: u64::from_le_bytes(word(1)?),
            },
            journal: u64::from_le_bytes(word(2)?),
            next: i64::from_le_bytes(word(3)?),
        })
    }
}

/// Why the saved place cannot be used and the drive is read in full.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FullBecause {
    /// Nothing saved, or saved by another indexer.
    NothingSaved,
    /// Saved for another drive (another drive in the same place, or this
    /// one formatted again).
    OtherDrive,
    /// The journal was just switched on.
    JournalNew,
    /// The journal was deleted and made again since.
    JournalChanged,
    /// The journal no longer holds the changes from the saved position on.
    PositionGone,
}

/// Where to read the journal on from, or why the drive is read in full.
#[cfg(any(windows, test))]
pub(crate) fn resume(
    saved: Option<&[u8]>,
    drive: DriveId,
    journal: JournalNow,
    journal_new: bool,
) -> Result<i64, FullBecause> {
    if journal_new {
        return Err(FullBecause::JournalNew);
    }
    let c = saved
        .and_then(Cursor::from_bytes)
        .ok_or(FullBecause::NothingSaved)?;
    if c.drive != drive {
        return Err(FullBecause::OtherDrive);
    }
    if c.journal != journal.id {
        return Err(FullBecause::JournalChanged);
    }
    if c.next < journal.first || c.next > journal.next {
        return Err(FullBecause::PositionGone);
    }
    Ok(c.next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRIVE: DriveId = DriveId {
        serial: 0xABCD,
        size: 3 << 30,
    };
    const NOW: JournalNow = JournalNow {
        id: 77,
        first: 1000,
        next: 5000,
    };

    fn saved(drive: DriveId, journal: u64, next: i64) -> Vec<u8> {
        Cursor {
            drive,
            journal,
            next,
        }
        .to_bytes()
    }

    #[test]
    fn a_cursor_reads_back_as_written() {
        let c = Cursor {
            drive: DRIVE,
            journal: 77,
            next: -3,
        };
        assert_eq!(Cursor::from_bytes(&c.to_bytes()), Some(c));
        assert_eq!(Cursor::from_bytes(&DRIVE.to_cursor()), None);
        assert_eq!(Cursor::from_bytes(&[]), None);
    }

    #[test]
    fn the_saved_position_is_used_only_when_the_journal_holds_what_follows() {
        let ok = saved(DRIVE, 77, 4000);
        assert_eq!(resume(Some(&ok), DRIVE, NOW, false), Ok(4000));
        assert_eq!(
            resume(Some(&saved(DRIVE, 77, 1000)), DRIVE, NOW, false),
            Ok(1000)
        );
        assert_eq!(
            resume(Some(&saved(DRIVE, 77, 5000)), DRIVE, NOW, false),
            Ok(5000)
        );

        assert_eq!(
            resume(Some(&ok), DRIVE, NOW, true),
            Err(FullBecause::JournalNew)
        );
        assert_eq!(
            resume(None, DRIVE, NOW, false),
            Err(FullBecause::NothingSaved)
        );
        assert_eq!(
            resume(Some(&DRIVE.to_cursor()), DRIVE, NOW, false),
            Err(FullBecause::NothingSaved)
        );
        let other = DriveId { serial: 1, ..DRIVE };
        assert_eq!(
            resume(Some(&ok), other, NOW, false),
            Err(FullBecause::OtherDrive)
        );
        assert_eq!(
            resume(Some(&saved(DRIVE, 78, 4000)), DRIVE, NOW, false),
            Err(FullBecause::JournalChanged)
        );
        assert_eq!(
            resume(Some(&saved(DRIVE, 77, 999)), DRIVE, NOW, false),
            Err(FullBecause::PositionGone)
        );
        assert_eq!(
            resume(Some(&saved(DRIVE, 77, 5001)), DRIVE, NOW, false),
            Err(FullBecause::PositionGone)
        );
    }
}

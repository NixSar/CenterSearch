//! One file record of an NTFS drive's file table (`$MFT`), read from its
//! bytes.
//!
//! Layouts from Microsoft Learn's file system notes
//! (`FILE_RECORD_SEGMENT_HEADER`, `MULTI_SECTOR_HEADER`,
//! `ATTRIBUTE_RECORD_HEADER`, `FILE_NAME`), checked against the Linux
//! kernel's `fs/ntfs3/ntfs.h` and `run.c` and ntfs-3g's `layout.h`.
//! Where they differ, this follows the two open readers:
//! a folder is known by the record's folder flag, `$STANDARD_INFORMATION`'s
//! times and attributes are at 0x00 to 0x23, and a run with no cluster
//! field is sparse.

use serde::{Deserialize, Serialize};

/// The drive's top folder.
pub const ROOT: u64 = 5;
/// Records below this one, except [`ROOT`], are NTFS's own files.
pub const FIRST_USER: u64 = 16;

/// Why a record could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Damaged {
    /// Not a file record (no `FILE` at its start).
    Signature,
    /// The update sequence check failed: the record was not written whole.
    FixUp,
    /// A length or offset points outside the record.
    Layout,
}

/// One name of a file, in a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Name {
    /// Record number of the folder holding this name.
    pub parent: u64,
    /// `None` when the name is not valid Unicode.
    pub name: Option<String>,
}

/// From `$STANDARD_INFORMATION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Standard {
    /// Seconds since 1970-01-01 00:00 UTC.
    pub created: i64,
    pub modified: i64,
    pub hidden: bool,
    pub system: bool,
}

/// What one file record holds. A file spread over several records has a
/// base record and extension records ([`Record::base`]); its parts are put
/// together by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Record {
    /// The record's place in the file table.
    pub number: u64,
    /// Raised each time the record is freed.
    pub sequence: u16,
    /// For an extension record, the base record's number; 0 for a base
    /// record.
    pub base: u64,
    pub is_dir: bool,
    pub standard: Option<Standard>,
    /// Every name except the DOS short (8.3) names.
    pub names: Vec<Name>,
    /// Size of the unnamed data stream, from its first part.
    pub size: Option<u64>,
}

/// One run of clusters of a stream stored outside its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// First cluster on the drive; `None` for a sparse run (no clusters).
    pub lcn: Option<u64>,
    pub clusters: u64,
}

/// Attribute types.
const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const END: u32 = 0xFFFF_FFFF;

/// Record header flags.
const IN_USE: u16 = 0x0001;
const FOLDER: u16 = 0x0002;

/// `$STANDARD_INFORMATION` attributes.
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;

/// `$FILE_NAME` name kinds: 0 POSIX, 1 Windows, 2 DOS short name only, 3
/// Windows and DOS in one.
const DOS_ONLY: u8 = 2;

/// The low 48 bits of a file reference: the record number.
pub(crate) const RECORD_NUMBER: u64 = (1 << 48) - 1;

/// The second and later names of a file carry their number here, above
/// the record number.
pub(crate) const NAME_SHIFT: u32 = 48;
/// Names of one file that get a key; any beyond are left out.
pub(crate) const MAX_NAMES: u64 = 1 << 16;

/// The index key of name number `name` (counted over the file's names in
/// [`Record::names`] order) of record `record`.
pub(crate) fn key(record: u64, name: u64) -> u64 {
    record | name << NAME_SHIFT
}

/// `bytes` as a little-endian unsigned number (at most 8 bytes).
pub(crate) fn le_bytes(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0u64, |v, &b| (v << 8) | u64::from(b))
}

/// Little-endian unsigned number of `n` bytes at `at`.
fn le(buf: &[u8], at: usize, n: usize) -> Result<u64, Damaged> {
    let end = at.checked_add(n).ok_or(Damaged::Layout)?;
    let bytes = buf.get(at..end).ok_or(Damaged::Layout)?;
    Ok(le_bytes(bytes))
}

fn u16_at(buf: &[u8], at: usize) -> Result<u16, Damaged> {
    Ok(le(buf, at, 2)? as u16)
}

fn u32_at(buf: &[u8], at: usize) -> Result<u32, Damaged> {
    Ok(le(buf, at, 4)? as u32)
}

fn u64_at(buf: &[u8], at: usize) -> Result<u64, Damaged> {
    le(buf, at, 8)
}

fn check_signature(buf: &[u8]) -> Result<(), Damaged> {
    if buf.get(0..4) == Some(b"FILE") {
        Ok(())
    } else {
        Err(Damaged::Signature)
    }
}

/// Checks the record's update sequence and puts back the bytes it
/// replaced. The array holds the sequence number, then one saved value
/// for each equal part of the record (512 bytes as a rule); the
/// last two bytes of each part must hold the sequence number.
pub fn fix_up(buf: &mut [u8]) -> Result<(), Damaged> {
    check_signature(buf)?;
    let at = usize::from(u16_at(buf, 4)?);
    let count = usize::from(u16_at(buf, 6)?);
    let parts = count
        .checked_sub(1)
        .filter(|&p| p > 0)
        .ok_or(Damaged::FixUp)?;
    if !buf.len().is_multiple_of(parts) || at + count * 2 > buf.len() / parts {
        return Err(Damaged::FixUp);
    }
    let part = buf.len() / parts;
    let usn = [buf[at], buf[at + 1]];
    for i in 0..parts {
        let end = (i + 1) * part - 2;
        if buf[end..end + 2] != usn {
            return Err(Damaged::FixUp);
        }
        let saved = at + 2 + i * 2;
        buf[end] = buf[saved];
        buf[end + 1] = buf[saved + 1];
    }
    Ok(())
}

/// One attribute: where it starts in the record, and its length.
struct Attribute {
    at: usize,
    len: usize,
    kind: u32,
    outside: bool,
    named: bool,
}

/// The attributes of a fixed-up record, checked to lie inside its used
/// part.
fn attributes(buf: &[u8]) -> Result<Vec<Attribute>, Damaged> {
    let used = (u32_at(buf, 0x18)? as usize).min(buf.len());
    let mut at = usize::from(u16_at(buf, 0x14)?);
    let mut out = Vec::new();
    loop {
        if at + 4 > used {
            return Err(Damaged::Layout);
        }
        let kind = u32_at(buf, at)?;
        if kind == END {
            return Ok(out);
        }
        let len = u32_at(buf, at + 4)? as usize;
        if len < 0x18 || !len.is_multiple_of(8) || at + len > used {
            return Err(Damaged::Layout);
        }
        out.push(Attribute {
            at,
            len,
            kind,
            outside: buf[at + 8] != 0,
            named: buf[at + 9] != 0,
        });
        at += len;
    }
}

/// The value of an attribute held inside the record.
fn value<'a>(buf: &'a [u8], a: &Attribute) -> Result<&'a [u8], Damaged> {
    let len = u32_at(buf, a.at + 0x10)? as usize;
    let off = usize::from(u16_at(buf, a.at + 0x14)?);
    if off + len > a.len {
        return Err(Damaged::Layout);
    }
    Ok(&buf[a.at + off..a.at + off + len])
}

fn standard(v: &[u8]) -> Result<Standard, Damaged> {
    let attributes = u32_at(v, 0x20)?;
    Ok(Standard {
        created: unix_seconds(u64_at(v, 0)?),
        modified: unix_seconds(u64_at(v, 8)?),
        hidden: attributes & HIDDEN != 0,
        system: attributes & SYSTEM != 0,
    })
}

/// A `$FILE_NAME` value; `None` for a DOS short name.
fn file_name(v: &[u8]) -> Result<Option<Name>, Damaged> {
    let parent = u64_at(v, 0)? & RECORD_NUMBER;
    let units = usize::from(*v.get(0x40).ok_or(Damaged::Layout)?);
    let kind = *v.get(0x41).ok_or(Damaged::Layout)?;
    let bytes = v.get(0x42..0x42 + units * 2).ok_or(Damaged::Layout)?;
    if kind == DOS_ONLY {
        return Ok(None);
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    Ok(Some(Name {
        parent,
        name: String::from_utf16(&units).ok(),
    }))
}

/// Reads the record at place `number` from `buf`, already fixed up.
/// `Ok(None)` for a record not in use.
pub fn parse(buf: &[u8], number: u64) -> Result<Option<Record>, Damaged> {
    check_signature(buf)?;
    let flags = u16_at(buf, 0x16)?;
    if flags & IN_USE == 0 {
        return Ok(None);
    }
    let mut r = Record {
        number,
        sequence: u16_at(buf, 0x10)?,
        base: u64_at(buf, 0x20)? & RECORD_NUMBER,
        is_dir: flags & FOLDER != 0,
        ..Record::default()
    };
    for a in attributes(buf)? {
        match (a.kind, a.outside, a.named) {
            (STANDARD_INFORMATION, false, _) => r.standard = Some(standard(value(buf, &a)?)?),
            (FILE_NAME, false, _) => r.names.extend(file_name(value(buf, &a)?)?),
            (DATA, false, false) => r.size = Some(value(buf, &a)?.len() as u64),
            // Its first part (lowest virtual cluster 0) holds the size.
            (DATA, true, false) if u64_at(buf, a.at + 0x10)? == 0 => {
                r.size = Some(u64_at(buf, a.at + 0x30)?);
            }
            _ => {}
        }
    }
    Ok(Some(r))
}

/// The other records a file's attribute list names (fixed up), in order,
/// each once: where the rest of a file spread over several records lies.
/// Empty when the record has no attribute list; `None` when the list
/// itself lies outside the record ([`attribute_list_runs`]).
pub fn extension_records(buf: &[u8], number: u64) -> Result<Option<Vec<u64>>, Damaged> {
    let Some(a) = attributes(buf)?
        .into_iter()
        .find(|a| a.kind == ATTRIBUTE_LIST)
    else {
        return Ok(Some(Vec::new()));
    };
    if a.outside {
        return Ok(None);
    }
    list_records(value(buf, &a)?, number).map(Some)
}

/// The records an attribute list's bytes name, other than `number`, in
/// order, each once.
pub fn list_records(list: &[u8], number: u64) -> Result<Vec<u64>, Damaged> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 0x18 <= list.len() {
        let len = usize::from(u16_at(list, at + 4)?);
        if len < 0x18 {
            return Err(Damaged::Layout);
        }
        let record = u64_at(list, at + 0x10)? & RECORD_NUMBER;
        if record != number && !out.contains(&record) {
            out.push(record);
        }
        at += len;
    }
    Ok(out)
}

/// For an attribute list held outside its record: its length in bytes and
/// its runs. `None` when the record has no such list.
pub fn attribute_list_runs(buf: &[u8]) -> Result<Option<(u64, Vec<Run>)>, Damaged> {
    let Some(a) = attributes(buf)?
        .into_iter()
        .find(|a| a.kind == ATTRIBUTE_LIST && a.outside)
    else {
        return Ok(None);
    };
    let size = u64_at(buf, a.at + 0x30)?;
    Ok(Some((size, outside_runs(buf, &a)?)))
}

fn outside_runs(buf: &[u8], a: &Attribute) -> Result<Vec<Run>, Damaged> {
    let start = usize::from(u16_at(buf, a.at + 0x20)?);
    let pairs = buf.get(a.at + start..a.at + a.len).ok_or(Damaged::Layout)?;
    runs(pairs)
}

/// [`fix_up`], then [`parse`].
pub fn read(buf: &mut [u8], number: u64) -> Result<Option<Record>, Damaged> {
    fix_up(buf)?;
    parse(buf, number)
}

/// The runs of the unnamed data stream in this record (fixed up), with the
/// first virtual cluster they start at. `Ok(None)` when the stream is not
/// in this record or is held inside it.
pub fn data_runs(buf: &[u8]) -> Result<Option<(u64, Vec<Run>)>, Damaged> {
    check_signature(buf)?;
    let Some(a) = attributes(buf)?
        .into_iter()
        .find(|a| a.kind == DATA && a.outside && !a.named)
    else {
        return Ok(None);
    };
    let first_vcn = u64_at(buf, a.at + 0x10)?;
    Ok(Some((first_vcn, outside_runs(buf, &a)?)))
}

/// Decodes mapping pairs: a header byte (low half: bytes of the run's
/// length; high half: bytes of its start, relative to the previous run's
/// start and signed; 0 for a sparse run), then those bytes; a 0 header
/// ends the list.
fn runs(pairs: &[u8]) -> Result<Vec<Run>, Damaged> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut lcn: i64 = 0;
    loop {
        let head = *pairs.get(at).ok_or(Damaged::Layout)?;
        let (len_bytes, start_bytes) = (usize::from(head & 0xF), usize::from(head >> 4));
        if len_bytes == 0 {
            return Ok(out);
        }
        if len_bytes > 8 || start_bytes > 8 {
            return Err(Damaged::Layout);
        }
        let clusters = le(pairs, at + 1, len_bytes)?;
        if clusters == 0 {
            return Err(Damaged::Layout);
        }
        let start = if start_bytes == 0 {
            None
        } else {
            let raw = le(pairs, at + 1 + len_bytes, start_bytes)?;
            // Sign-extended from its top byte.
            let shift = 64 - 8 * start_bytes as u32;
            let delta = ((raw << shift) as i64) >> shift;
            if delta == 0 {
                return Err(Damaged::Layout);
            }
            lcn = lcn
                .checked_add(delta)
                .filter(|&l| l >= 0)
                .ok_or(Damaged::Layout)?;
            Some(lcn as u64)
        };
        out.push(Run {
            lcn: start,
            clusters,
        });
        at += 1 + len_bytes + start_bytes;
    }
}

/// Seconds since 1970 UTC from a Windows file time (100 ns steps since
/// 1601 UTC).
pub fn unix_seconds(file_time: u64) -> i64 {
    const SECONDS_1601_TO_1970: i64 = 11_644_473_600;
    (file_time as i64).div_euclid(10_000_000) - SECONDS_1601_TO_1970
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Build;

    const FILE_TIME_2026: u64 = 134_100_000_000_000_000;

    fn read_ok(b: &Build, number: u64) -> Record {
        read(&mut b.bytes(), number).unwrap().unwrap()
    }

    #[test]
    fn fix_up_puts_back_the_bytes_and_catches_a_torn_write() {
        let b = Build::file().standard(1, 2, 0).name(ROOT, 1, "a.txt");
        let mut on_disk = b.bytes();
        assert_ne!(on_disk, b.plain());
        fix_up(&mut on_disk).unwrap();
        assert_eq!(on_disk[..0x30], b.plain()[..0x30]);
        assert_eq!(on_disk[0x38..], b.plain()[0x38..]);

        // The second 512-byte part from an older write.
        let mut torn = b.bytes();
        torn[1022] = 0x41;
        assert_eq!(fix_up(&mut torn), Err(Damaged::FixUp));
    }

    #[test]
    fn a_file_with_its_times_flags_names_and_size() {
        let b = Build::file()
            .standard(
                FILE_TIME_2026,
                FILE_TIME_2026 + 25_000_000,
                0x2 | 0x4 | 0x20,
            )
            .name(40, 2, "REPORT~1.TXT")
            .name(40, 1, "Report for 2026.txt")
            .resident(0x80, "", b"hello");
        let r = read_ok(&b, 1234);
        assert_eq!(r.number, 1234);
        assert_eq!(r.sequence, 7);
        assert_eq!(r.base, 0);
        assert!(!r.is_dir);
        let s = r.standard.unwrap();
        assert_eq!(s.created, unix_seconds(FILE_TIME_2026));
        assert_eq!(s.modified, unix_seconds(FILE_TIME_2026) + 2);
        assert!(s.hidden && s.system);
        // The DOS short name is left out.
        assert_eq!(
            r.names,
            vec![Name {
                parent: 40,
                name: Some("Report for 2026.txt".into())
            }]
        );
        assert_eq!(r.size, Some(5));
    }

    #[test]
    fn a_folder_has_no_size_and_is_known_by_its_flag() {
        let b = Build::folder().standard(1, 1, 0).name(ROOT, 3, "Photos");
        let r = read_ok(&b, 100);
        assert!(r.is_dir);
        assert_eq!(r.size, None);
        let s = r.standard.unwrap();
        assert!(!s.hidden && !s.system);
        assert_eq!(r.names[0].name.as_deref(), Some("Photos"));
    }

    #[test]
    fn hard_links_and_posix_names_are_each_a_name() {
        let b = Build::file()
            .standard(1, 1, 0)
            .name(40, 1, "one.txt")
            .name(41, 0, "Two.TXT")
            .name(42, 3, "THREE.TXT");
        let names: Vec<(u64, String)> = read_ok(&b, 50)
            .names
            .into_iter()
            .map(|n| (n.parent, n.name.unwrap()))
            .collect();
        assert_eq!(
            names,
            vec![
                (40, "one.txt".into()),
                (41, "Two.TXT".into()),
                (42, "THREE.TXT".into())
            ]
        );
    }

    #[test]
    fn a_name_that_is_not_valid_unicode_is_kept_without_text() {
        let b = Build::file()
            .standard(1, 1, 0)
            .name_units(40, 1, &[0x61, 0xD800, 0x62]);
        assert_eq!(
            read_ok(&b, 50).names,
            vec![Name {
                parent: 40,
                name: None
            }]
        );
    }

    #[test]
    fn size_held_outside_the_record_comes_from_the_first_part_only() {
        let first = Build::file()
            .standard(1, 1, 0)
            .name(40, 1, "big.bin")
            .outside(0x80, "", 0, 5_000_000_000, &[0x11, 0x08, 0x20, 0x00]);
        assert_eq!(read_ok(&first, 60).size, Some(5_000_000_000));

        // A later part of the same stream, in an extension record.
        let later = Build::file()
            .base(60)
            .outside(0x80, "", 1000, 0, &[0x11, 0x08, 0x20, 0x00]);
        let r = read_ok(&later, 61);
        assert_eq!(r.base, 60);
        assert_eq!(r.size, None);
        assert_eq!(r.standard, None);
    }

    #[test]
    fn named_streams_do_not_count_as_the_size() {
        let b = Build::file()
            .standard(1, 1, 0)
            .name(40, 1, "a.txt")
            .resident(0x80, "Zone.Identifier", b"[ZoneTransfer]")
            .resident(0x80, "", b"abc");
        assert_eq!(read_ok(&b, 70).size, Some(3));
    }

    #[test]
    fn an_extension_record_gives_its_names_to_the_base() {
        let b = Build::file().base(80).name(43, 1, "link-301.txt");
        let r = read_ok(&b, 81);
        assert_eq!(r.base, 80);
        assert_eq!(r.names.len(), 1);
    }

    /// An attribute list entry: type, the record holding it, first
    /// virtual cluster.
    fn list_entry(kind: u32, record: u64, vcn: u64) -> Vec<u8> {
        let mut e = vec![0u8; 0x20];
        e[0..4].copy_from_slice(&kind.to_le_bytes());
        e[4..6].copy_from_slice(&0x20u16.to_le_bytes());
        e[7] = 0x1A;
        e[8..16].copy_from_slice(&vcn.to_le_bytes());
        e[0x10..0x18].copy_from_slice(&(record | 2 << 48).to_le_bytes());
        e
    }

    #[test]
    fn an_attribute_list_names_the_extension_records() {
        let mut list = list_entry(0x10, 300, 0);
        list.extend(list_entry(0x30, 300, 0));
        list.extend(list_entry(0x30, 301, 0));
        list.extend(list_entry(0x30, 302, 0));
        list.extend(list_entry(0x80, 302, 0));
        list.extend(list_entry(0x80, 303, 9));
        let b = Build::file()
            .resident(0x20, "", &list)
            .standard(1, 1, 0)
            .name(40, 1, "many links.txt");
        let mut bytes = b.bytes();
        fix_up(&mut bytes).unwrap();
        assert_eq!(
            extension_records(&bytes, 300),
            Ok(Some(vec![301, 302, 303]))
        );

        let none = Build::file().standard(1, 1, 0).name(40, 1, "plain.txt");
        let mut bytes = none.bytes();
        fix_up(&mut bytes).unwrap();
        assert_eq!(extension_records(&bytes, 300), Ok(Some(Vec::new())));

        // A list too long for the record lies outside it.
        let outside = Build::file()
            .outside(0x20, "", 0, 4096, &[0x11, 0x01, 0x40, 0x00])
            .standard(1, 1, 0);
        let mut bytes = outside.bytes();
        fix_up(&mut bytes).unwrap();
        assert_eq!(extension_records(&bytes, 300), Ok(None));
        assert_eq!(
            attribute_list_runs(&bytes),
            Ok(Some((
                4096,
                vec![Run {
                    lcn: Some(0x40),
                    clusters: 1
                }]
            )))
        );
        let entries = [list_entry(0x10, 300, 0), list_entry(0x30, 305, 0)].concat();
        assert_eq!(list_records(&entries, 300), Ok(vec![305]));
    }

    #[test]
    fn a_record_not_in_use_is_skipped() {
        let b = Build::file()
            .standard(1, 1, 0)
            .name(40, 1, "gone.txt")
            .not_in_use();
        assert_eq!(read(&mut b.bytes(), 90), Ok(None));
    }

    #[test]
    fn damaged_records_are_refused() {
        let b = Build::file().standard(1, 1, 0).name(40, 1, "a.txt");

        let mut bad = b.bytes();
        bad[0..4].copy_from_slice(b"BAAD");
        assert_eq!(read(&mut bad, 1), Err(Damaged::Signature));

        // An attribute length running past the used part.
        let mut long = b.plain();
        long[0x3C..0x40].copy_from_slice(&900u32.to_le_bytes());
        assert_eq!(parse(&long, 1), Err(Damaged::Layout));

        // An attribute length of 0 would never end.
        let mut zero = b.plain();
        zero[0x3C..0x40].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse(&zero, 1), Err(Damaged::Layout));

        // A first attribute past the end.
        let mut off = b.plain();
        off[0x14..0x16].copy_from_slice(&2000u16.to_le_bytes());
        assert_eq!(parse(&off, 1), Err(Damaged::Layout));

        // A name longer than its value.
        let mut name = b.plain();
        let fn_value = 0x38 + 0x60 + 0x18;
        name[fn_value + 0x40] = 200;
        assert_eq!(parse(&name, 1), Err(Damaged::Layout));

        // Too short to hold a header.
        assert_eq!(read(&mut [0u8; 16], 1), Err(Damaged::Signature));
    }

    #[test]
    fn runs_of_the_file_table_itself() {
        // 8 clusters at 0x20; 0x10 clusters 0x10 back (at 0x10); 4 sparse;
        // 0x100 clusters at 0x10 + 0x7FF0 = 0x8000.
        let pairs = [
            0x11, 0x08, 0x20, //
            0x11, 0x10, 0xF0, //
            0x01, 0x04, //
            0x22, 0x00, 0x01, 0xF0, 0x7F, //
            0x00,
        ];
        let b = Build::file()
            .standard(1, 1, 0)
            .name(ROOT, 3, "$MFT")
            .outside(0x80, "", 0, 0x11C * 4096, &pairs);
        let mut on_disk = b.bytes();
        fix_up(&mut on_disk).unwrap();
        let (vcn, runs) = data_runs(&on_disk).unwrap().unwrap();
        assert_eq!(vcn, 0);
        assert_eq!(
            runs,
            vec![
                Run {
                    lcn: Some(0x20),
                    clusters: 8
                },
                Run {
                    lcn: Some(0x10),
                    clusters: 0x10
                },
                Run {
                    lcn: None,
                    clusters: 4
                },
                Run {
                    lcn: Some(0x8000),
                    clusters: 0x100
                },
            ]
        );

        // Held inside the record: no runs.
        let small = Build::file().resident(0x80, "", b"x").plain();
        assert_eq!(data_runs(&small), Ok(None));

        // A run reaching before the drive's start, and one with no end.
        // The second fills the attribute to its end, so no padding ends it.
        let no_end = [0x11u8, 0x08, 0x10, 0x11, 0x08, 0x10, 0x11, 0x08];
        for pairs in [&[0x11u8, 0x08, 0x80, 0x00][..], &no_end[..]] {
            let b = Build::file().outside(0x80, "", 0, 4096, pairs).plain();
            assert_eq!(data_runs(&b), Err(Damaged::Layout));
        }
    }

    #[test]
    fn file_times_become_seconds_since_1970() {
        assert_eq!(unix_seconds(116_444_736_000_000_000), 0);
        assert_eq!(unix_seconds(116_444_736_000_000_000 + 15_000_000), 1);
        assert_eq!(unix_seconds(116_444_736_000_000_000 - 1), -1);
        assert_eq!(unix_seconds(0), -11_644_473_600);
    }
}

//! Reads a whole NTFS file table (`$MFT`) from the drive's device and turns
//! it into index entries.
//!
//! The boot sector says where the file table starts and how large its
//! records are; the file table's own first record says where its pieces
//! lie. A file table so split up that its own record needs extension
//! records has those found as the reading reaches them. The table is read
//! in large sequential pieces, each piece's records on all processor
//! cores.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::Arc;

use index_store::NewEntry;
use index_store::ignore::{Ignored, Standing};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::record::{self, Damaged, FIRST_USER, ROOT, Record, Run};

/// Reads bytes from a drive. Offsets and lengths are whole sectors.
pub trait Device: Sync {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// From the boot sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub sector: u64,
    pub cluster: u64,
    /// Bytes per file record.
    pub record: usize,
    /// First cluster of the file table.
    pub mft_cluster: u64,
}

/// What a full read found.
#[derive(Debug, Default)]
pub struct FullRead {
    pub entries: Vec<NewEntry>,
    /// File records that could not be read (torn or damaged).
    pub damaged: u64,
    /// Names the index cannot hold (not valid Unicode).
    pub unnamed: u64,
}

/// How much of the file table is read at once.
const PIECE: u64 = 4 << 20;

/// The bytes read first: the boot sector, in whole sectors of any size.
const BOOT_READ: usize = 4096;

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn le(buf: &[u8], at: usize, n: usize) -> u64 {
    record::le_bytes(&buf[at..at + n])
}

/// Reads the boot sector's layout. Fails when it is not NTFS's.
pub fn geometry(boot: &[u8]) -> io::Result<Geometry> {
    if boot.len() < 512 || &boot[3..11] != b"NTFS    " {
        return Err(invalid("not an NTFS drive"));
    }
    let sector = le(boot, 0x0B, 2);
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return Err(invalid("unusual sector size"));
    }
    let per_cluster = boot[0x0D];
    // Above 0x80 the value is a power of two, written negated.
    let per_cluster = if per_cluster > 0x80 {
        1u64.checked_shl(256 - u32::from(per_cluster))
            .ok_or_else(|| invalid("unusual cluster size"))?
    } else {
        u64::from(per_cluster)
    };
    let cluster = sector
        .checked_mul(per_cluster)
        .ok_or_else(|| invalid("unusual cluster size"))?;
    if cluster == 0 || !cluster.is_power_of_two() || cluster > 2 << 20 {
        return Err(invalid("unusual cluster size"));
    }
    let per_record = boot[0x40] as i8;
    let record = if per_record > 0 {
        cluster * per_record as u64
    } else {
        1u64.checked_shl(u32::from(per_record.unsigned_abs()))
            .ok_or_else(|| invalid("unusual record size"))?
    };
    if !(512..=65536).contains(&record) || !record.is_power_of_two() {
        return Err(invalid("unusual record size"));
    }
    Ok(Geometry {
        sector,
        cluster,
        record: record as usize,
        mft_cluster: le(boot, 0x30, 8),
    })
}

/// Reads `len` bytes at `offset`, which need not be whole sectors.
pub(crate) fn read_span(
    dev: &dyn Device,
    g: &Geometry,
    offset: u64,
    len: usize,
) -> io::Result<Vec<u8>> {
    let start = offset - offset % g.sector;
    let end = offset
        .checked_add(len as u64)
        .and_then(|e| e.checked_next_multiple_of(g.sector))
        .ok_or_else(|| invalid("a place past the end of the drive"))?;
    let mut buf = vec![0u8; (end - start) as usize];
    dev.read_at(start, &mut buf)?;
    let skip = (offset - start) as usize;
    Ok(buf[skip..skip + len].to_vec())
}

/// Where the file table's bytes lie: its runs by first virtual cluster.
#[derive(Default)]
struct Extents(BTreeMap<u64, Vec<Run>>);

impl Extents {
    fn add(&mut self, first_vcn: u64, runs: Vec<Run>) {
        self.0.entry(first_vcn).or_insert(runs);
    }

    /// The drive offset of the file table's byte `pos` and how many bytes
    /// lie there in one piece; `None` when that part is not known yet.
    fn locate(&self, pos: u64, cluster: u64) -> io::Result<Option<(u64, u64)>> {
        let vcn = pos / cluster;
        let Some((&first, runs)) = self.0.range(..=vcn).next_back() else {
            return Ok(None);
        };
        let far = || invalid("the file table lies past the end of the drive");
        let mut at = first;
        for run in runs {
            let next = at.checked_add(run.clusters).ok_or_else(far)?;
            if vcn < next {
                let lcn = run.lcn.ok_or_else(|| invalid("the file table has a gap"))?;
                let within = pos - at * cluster;
                let left = next.saturating_mul(cluster) - pos;
                let offset = lcn
                    .checked_mul(cluster)
                    .and_then(|o| o.checked_add(within))
                    .ok_or_else(far)?;
                return Ok(Some((offset, left)));
            }
            at = next;
        }
        Ok(None)
    }
}

/// One file put together from its base and extension records.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// The base record is in use.
    present: bool,
    is_dir: bool,
    standard: Option<record::Standard>,
    /// Names held in the base record.
    names: Vec<record::Name>,
    /// Names held in extension records, in record number order (the order
    /// the table is read in).
    more_names: Vec<record::Name>,
    size: Option<u64>,
}

impl File {
    /// Every name: the base record's, then the extension records' in
    /// record number order, as the change journal path orders them, so a
    /// name keeps its key whichever way the file was read.
    pub fn names(&self) -> impl Iterator<Item = &record::Name> {
        self.names.iter().chain(&self.more_names)
    }
}

/// Reads the whole file table and makes the entries: one per name of each
/// file and folder in use, keyed by record number (later names of a file
/// with the name's number in the top 16 bits), the top folder being
/// [`ROOT`]. NTFS's own files and what `$Extend` holds are left out, and
/// so are `excluded` folders (each as its names from the top folder,
/// upper and lower case aside on Windows) with everything inside them.
pub fn full_read(dev: &dyn Device, excluded: &[Vec<String>]) -> io::Result<FullRead> {
    full_read_until(dev, ROOT, &LeftOut::folders(excluded), &|| false)
}

/// What is not indexed, with everything inside it.
#[derive(Debug, Clone, Default)]
pub(crate) struct LeftOut {
    /// Folders, each as its names from the folder listed.
    pub folders: Vec<Vec<String>>,
    /// The list of temporary and system files.
    pub ignored: Ignored,
}

impl LeftOut {
    pub(crate) fn folders(folders: &[Vec<String>]) -> Self {
        Self {
            folders: folders.to_vec(),
            ignored: Ignored::default(),
        }
    }
}

/// [`full_read`] of what lies below the folder with record number `top`
/// alone, given up with `ErrorKind::Interrupted` once `stopped` says so
/// (asked between pieces).
pub(crate) fn full_read_until(
    dev: &dyn Device,
    top: u64,
    left_out: &LeftOut,
    stopped: &dyn Fn() -> bool,
) -> io::Result<FullRead> {
    let table = read_table(dev, stopped)?;
    Ok(table.below(top, left_out))
}

/// The whole file table, put together.
pub struct Table {
    files: Files,
    damaged: u64,
}

impl Table {
    /// A table of `files`, by record number, with how many of its records
    /// could not be read.
    pub fn new(files: Vec<File>, damaged: u64) -> Self {
        Self {
            files: Files::Own(files),
            damaged,
        }
    }

    /// What [`Table::new`] was made of.
    pub fn into_parts(self) -> (Vec<File>, u64) {
        let files = match self.files {
            Files::Own(files) => files,
            Files::Shared(files) => Arc::unwrap_or_clone(files),
        };
        (files, self.damaged)
    }

    /// What lies below the folder with record number `top`, without what is
    /// `left_out`.
    pub(crate) fn below(self, top: u64, left_out: &LeftOut) -> FullRead {
        let (entries, unnamed) = entries(self.files, top, left_out);
        FullRead {
            entries,
            damaged: self.damaged,
            unnamed,
        }
    }

    /// The same table twice, for several folders.
    pub(crate) fn share(self) -> (Self, Self) {
        let Table { files, damaged } = self;
        let files = match files {
            Files::Own(files) => Arc::new(files),
            Files::Shared(files) => files,
        };
        let one = |files| Table {
            files: Files::Shared(files),
            damaged,
        };
        (one(files.clone()), one(files))
    }
}

/// The files of a table, by record number.
enum Files {
    /// Of one reader: names are moved out of it.
    Own(Vec<File>),
    Shared(Arc<Vec<File>>),
}

impl Files {
    fn take(&mut self, n: usize) -> File {
        match self {
            Files::Own(files) => std::mem::take(&mut files[n]),
            Files::Shared(files) => files[n].clone(),
        }
    }
}

impl std::ops::Deref for Files {
    type Target = [File];

    fn deref(&self) -> &[File] {
        match self {
            Files::Own(files) => files,
            Files::Shared(files) => files,
        }
    }
}

/// Reads the whole file table, given up as [`full_read_until`] says.
pub(crate) fn read_table(dev: &dyn Device, stopped: &dyn Fn() -> bool) -> io::Result<Table> {
    let mut boot = vec![0u8; BOOT_READ];
    dev.read_at(0, &mut boot)?;
    let g = geometry(&boot)?;

    let mft = g
        .mft_cluster
        .checked_mul(g.cluster)
        .ok_or_else(|| invalid("the file table lies past the end of the drive"))?;
    let mut first = read_span(dev, &g, mft, g.record)?;
    let table = record::read(&mut first, 0)
        .ok()
        .flatten()
        .ok_or_else(|| invalid("the file table's own record is damaged"))?;
    let size = table
        .size
        .ok_or_else(|| invalid("the file table's own record has no size"))?;
    let (vcn, runs) = record::data_runs(&first)
        .ok()
        .flatten()
        .ok_or_else(|| invalid("the file table's own record has no runs"))?;
    let mut extents = Extents::default();
    extents.add(vcn, runs);

    // The list of files grows with what is read, never by a size or a
    // record number taken from the drive alone.
    let mut files: Vec<File> = Vec::new();
    // Extension records whose base lies further on, by base.
    let mut pending: BTreeMap<u64, Vec<Record>> = BTreeMap::new();
    let mut damaged = 0u64;
    let mut around = Around::new(dev, &g);

    let mut pos = 0u64;
    while pos < size {
        if stopped() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        let (at, left) = extents
            .locate(pos, g.cluster)?
            .ok_or_else(|| invalid("part of the file table cannot be found"))?;
        let len = left.min(PIECE).min(size - pos);
        let len = len - len % g.record as u64;
        if len == 0 {
            return Err(invalid("the file table's pieces do not hold whole records"));
        }
        let mut piece = vec![0u8; len as usize];
        damaged += around.read(at, &mut piece, stopped)? / g.record as u64;
        let first_number = pos / g.record as u64;
        let end = (first_number + len / g.record as u64) as usize;
        if files.len() < end {
            files.resize_with(end, File::default);
        }
        let reached = pending.split_off(&(end as u64));
        for (_, parts) in std::mem::replace(&mut pending, reached) {
            for r in parts {
                merge(&mut files, &mut pending, r);
            }
        }
        let read: Vec<OneRecord> = piece
            .par_chunks_mut(g.record)
            .enumerate()
            .map(|(i, buf)| read_one(buf, first_number + i as u64))
            .collect();
        for (r, bad, more) in read {
            if bad {
                damaged += 1;
            }
            if let Some((vcn, runs)) = more {
                extents.add(vcn, runs);
            }
            if let Some(r) = r {
                merge(&mut files, &mut pending, r);
            }
        }
        pos += len;
    }

    Ok(Table::new(files, damaged))
}

/// The number of file records in the table, about the number of files and
/// folders on the drive; an error when its boot sector is not NTFS's or the
/// table's own record cannot be read.
pub(crate) fn table_len(dev: &dyn Device) -> io::Result<u64> {
    let mut boot = vec![0u8; BOOT_READ];
    dev.read_at(0, &mut boot)?;
    let g = geometry(&boot)?;
    let at = g
        .mft_cluster
        .checked_mul(g.cluster)
        .ok_or_else(|| invalid("the file table lies past the end of the drive"))?;
    let mut first = read_span(dev, &g, at, g.record)?;
    match record::read(&mut first, 0) {
        Ok(Some(table)) => Ok(table.size.unwrap_or(0) / g.record as u64),
        _ => Err(invalid("the file table's own record is damaged")),
    }
}

/// Reads pieces of the file table, passing over bad spots.
struct Around<'a> {
    dev: &'a dyn Device,
    /// The smallest part read on its own: a file record, or a sector when
    /// that is larger.
    unit: usize,
    /// Parts that may still be passed over.
    left: u32,
}

impl<'a> Around<'a> {
    /// Parts passed over at most. With more the drive is gone or failing.
    const MOST: u32 = 64;

    fn new(dev: &'a dyn Device, g: &Geometry) -> Self {
        Self {
            dev,
            unit: g.record.max(g.sector as usize),
            left: Self::MOST,
        }
    }

    /// Fills `buf` from the drive's byte `at` on and returns how many bytes
    /// of it cannot be read; those are zero, like records never written.
    fn read(&mut self, at: u64, buf: &mut [u8], stopped: &dyn Fn() -> bool) -> io::Result<u64> {
        let bad = self.parts(at, buf, stopped)?;
        if bad > 0 {
            // The drive itself is still there.
            self.dev.read_at(0, &mut [0u8; BOOT_READ])?;
        }
        Ok(bad)
    }

    fn parts(&mut self, at: u64, buf: &mut [u8], stopped: &dyn Fn() -> bool) -> io::Result<u64> {
        let Err(e) = self.dev.read_at(at, buf) else {
            return Ok(0);
        };
        if stopped() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if buf.len() <= self.unit {
            self.left = self.left.checked_sub(1).ok_or(e)?;
            buf.fill(0);
            return Ok(buf.len() as u64);
        }
        let half = (buf.len() / 2).next_multiple_of(self.unit);
        let (first, second) = buf.split_at_mut(half);
        let bad = self.parts(at, first, stopped)?;
        Ok(bad + self.parts(at + half as u64, second, stopped)?)
    }
}

/// One record read: what it holds, whether it is damaged, and, for an
/// extension record of the file table itself, more of the table's runs.
type OneRecord = (Option<Record>, bool, Option<(u64, Vec<Run>)>);

fn read_one(buf: &mut [u8], number: u64) -> OneRecord {
    // Never written: past what the file table has used so far.
    if buf[..4] == [0; 4] {
        return (None, false, None);
    }
    match record::read(buf, number) {
        Ok(Some(r)) => {
            // An extension record of record 0 names base 0 with a
            // sequence number on top; a base record names nothing.
            let base_ref = le(buf, 0x20, 8);
            let more = if number != 0 && base_ref != 0 && r.base == 0 {
                record::data_runs(buf).ok().flatten()
            } else {
                None
            };
            let r = (base_ref == 0 || r.base != 0).then_some(r);
            (r, false, more)
        }
        Ok(None) => (None, false, None),
        Err(Damaged::Signature | Damaged::FixUp | Damaged::Layout) => (None, true, None),
    }
}

/// Adds record `r` to its file. An extension record whose base is not
/// read yet waits in `pending`; one whose base is never reached (past the
/// end of the table) is dropped with it.
fn merge(files: &mut [File], pending: &mut BTreeMap<u64, Vec<Record>>, r: Record) {
    let at = if r.base != 0 { r.base } else { r.number };
    let Some(f) = usize::try_from(at).ok().and_then(|i| files.get_mut(i)) else {
        pending.entry(at).or_default().push(r);
        return;
    };
    if r.base == 0 {
        f.present = true;
        f.is_dir = r.is_dir;
    }
    if f.standard.is_none() {
        f.standard = r.standard;
    }
    if f.size.is_none() {
        f.size = r.size;
    }
    if r.base == 0 {
        f.names.extend(r.names);
    } else {
        f.more_names.extend(r.names);
    }
}

const UNKNOWN: u8 = 0;
const KEPT: u8 = 1;
const DROPPED: u8 = 2;
const VISITING: u8 = 3;

/// Which folders are listed.
struct Folders<'a> {
    top: u64,
    state: Vec<u8>,
    ignored: &'a Ignored,
    /// The standing of the folders the list says something of.
    standing: HashMap<u64, Standing>,
    /// That of every other folder.
    plain: Standing,
}

impl Folders<'_> {
    fn standing(&self, folder: u64) -> &Standing {
        self.standing.get(&folder).unwrap_or(&self.plain)
    }

    /// Whether folder `n` is the top folder, or it and every folder above it
    /// up to there are listed.
    fn kept(&mut self, files: &[File], n: u64) -> bool {
        let mut path = Vec::new();
        let answer = way_up(files, self.top, &mut self.state, n, &mut path);
        let mut kept = answer.is_some();
        let mut above = answer.unwrap_or(self.top);
        for i in path.into_iter().rev() {
            if kept {
                let name = files[i].names().next().and_then(|n| n.name.as_deref());
                let inside = self.ignored.enter(self.standing(above), name.unwrap_or(""));
                kept = inside.is_some();
                above = i as u64;
                if let Some(inside) = inside.filter(|s| *s != self.plain) {
                    self.standing.insert(above, inside);
                }
            }
            self.state[i] = if kept { KEPT } else { DROPPED };
        }
        kept
    }

    /// Whether the entry `name` in the folder `parent`, which is listed, is
    /// left out.
    fn leaves_out(&self, parent: u64, name: &str) -> bool {
        !self.ignored.is_empty() && self.ignored.enter(self.standing(parent), name).is_none()
    }
}

/// The nearest folder at or above `n` that is known to be listed, the ones
/// below it on the way added to `path`; `None` when there is none.
fn way_up(
    files: &[File],
    top: u64,
    state: &mut [u8],
    n: u64,
    path: &mut Vec<usize>,
) -> Option<u64> {
    let mut at = n;
    loop {
        if at == top {
            return Some(at);
        }
        let i = at as usize;
        if at < FIRST_USER || i >= files.len() {
            return None;
        }
        match state[i] {
            KEPT => return Some(at),
            DROPPED | VISITING => return None,
            _ => {}
        }
        let f = &files[i];
        let first = f.names().next()?;
        if !f.present || !f.is_dir || first.name.is_none() {
            return None;
        }
        state[i] = VISITING;
        path.push(i);
        at = first.parent;
    }
}

/// The folders `excluded` names below `top`, as record numbers. `any_case`:
/// upper and lower case are the same, as on Windows.
fn excluded_folders(
    files: &[File],
    top: u64,
    excluded: &[Vec<String>],
    any_case: bool,
) -> Vec<u64> {
    if excluded.is_empty() {
        return Vec::new();
    }
    let plain = |name: &str| {
        if any_case {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    };
    let mut children: HashMap<(u64, String), u64> = HashMap::new();
    for (n, f) in files.iter().enumerate() {
        if f.present && f.is_dir {
            for name in f.names() {
                if let Some(s) = &name.name {
                    children.insert((name.parent, plain(s)), n as u64);
                }
            }
        }
    }
    excluded
        .iter()
        .filter_map(|parts| {
            parts
                .iter()
                .try_fold(top, |at, part| children.get(&(at, plain(part))).copied())
        })
        .collect()
}

fn entries(mut files: Files, top: u64, left_out: &LeftOut) -> (Vec<NewEntry>, u64) {
    let mut folders = Folders {
        top,
        state: vec![UNKNOWN; files.len()],
        ignored: &left_out.ignored,
        standing: HashMap::from([(top, left_out.ignored.top())]),
        plain: Standing::default(),
    };
    for n in excluded_folders(&files, top, &left_out.folders, cfg!(windows)) {
        folders.state[n as usize] = DROPPED;
    }
    let mut out = Vec::new();
    let mut unnamed = 0;
    for n in FIRST_USER as usize..files.len() {
        if !files[n].present || folders.state[n] == DROPPED && files[n].is_dir {
            continue;
        }
        if files[n].is_dir {
            // Settled while its names are there: they may be taken below.
            folders.kept(&files, n as u64);
        }
        let f = files.take(n);
        let standard = f.standard.unwrap_or_default();
        let names = f.names.into_iter().chain(f.more_names);
        for (i, name) in names.take(record::MAX_NAMES as usize).enumerate() {
            let Some(text) = name.name else {
                unnamed += 1;
                continue;
            };
            if !folders.kept(&files, name.parent) || folders.leaves_out(name.parent, &text) {
                continue;
            }
            out.push(NewEntry {
                key: record::key(n as u64, i as u64),
                parent: name.parent,
                name: text,
                size: if f.is_dir { 0 } else { f.size.unwrap_or(0) },
                modified: standard.modified,
                created: standard.created,
                is_dir: f.is_dir,
                hidden: standard.hidden,
                system: standard.system,
            });
        }
    }
    (out, unnamed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Build, Drive};

    fn names(read: &FullRead) -> Vec<(u64, u64, String)> {
        let mut v: Vec<_> = read
            .entries
            .iter()
            .map(|e| (e.key, e.parent, e.name.clone()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn the_boot_sector_gives_the_layout() {
        let g = geometry(&Drive::new(4096).boot()).unwrap();
        assert_eq!(
            g,
            Geometry {
                sector: 512,
                cluster: 4096,
                record: 1024,
                mft_cluster: Drive::MFT_CLUSTER,
            }
        );
        let mut fat = Drive::new(4096).boot();
        fat[3..11].copy_from_slice(b"MSDOS5.0");
        assert!(geometry(&fat).is_err());
    }

    #[test]
    fn files_folders_and_their_details_become_entries() {
        let mut d = Drive::new(4096);
        d.put(
            20,
            Build::folder().standard(0, 0, 0).name(ROOT, 1, "Photos"),
        );
        d.put(
            21,
            Build::file()
                .standard(116_444_736_000_000_000, 116_444_736_100_000_000, 0x2)
                .name(20, 1, "cat.jpg")
                .resident(0x80, "", b"meow"),
        );
        d.put(22, Build::file().standard(0, 0, 0).name(ROOT, 1, "top.txt"));
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(read.damaged, 0);
        assert_eq!(
            names(&read),
            vec![
                (20, ROOT, "Photos".into()),
                (21, 20, "cat.jpg".into()),
                (22, ROOT, "top.txt".into())
            ]
        );
        let cat = read.entries.iter().find(|e| e.key == 21).unwrap();
        assert_eq!((cat.created, cat.modified), (0, 10));
        assert_eq!(cat.size, 4);
        assert!(cat.hidden && !cat.system && !cat.is_dir);
        let photos = read.entries.iter().find(|e| e.key == 20).unwrap();
        assert!(photos.is_dir);
        assert_eq!(photos.size, 0);
    }

    #[test]
    fn ntfs_own_files_extend_and_unused_records_are_left_out() {
        let mut d = Drive::new(4096);
        // $Extend (11) and what it holds.
        d.put(
            11,
            Build::folder().standard(0, 0, 0).name(ROOT, 3, "$Extend"),
        );
        d.put(24, Build::file().standard(0, 0, 0).name(11, 3, "$UsnJrnl"));
        d.put(
            25,
            Build::folder().standard(0, 0, 0).name(11, 3, "$RmMetadata"),
        );
        d.put(26, Build::file().standard(0, 0, 0).name(25, 3, "$Repair"));
        // Freed: not in use.
        d.put(27, Build::file().not_in_use().name(ROOT, 1, "gone.txt"));
        d.put(
            28,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "kept.txt"),
        );
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(names(&read), vec![(28, ROOT, "kept.txt".into())]);
    }

    #[test]
    fn hard_links_are_one_entry_per_name() {
        let mut d = Drive::new(4096);
        d.put(20, Build::folder().standard(0, 0, 0).name(ROOT, 1, "a"));
        d.put(
            21,
            Build::file()
                .standard(0, 0, 0)
                .name(ROOT, 1, "one.txt")
                .name(20, 1, "two.txt"),
        );
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(
            names(&read),
            vec![
                (20, ROOT, "a".into()),
                (21, ROOT, "one.txt".into()),
                (21 | 1 << 48, 20, "two.txt".into())
            ]
        );
    }

    #[test]
    fn names_in_extension_records_belong_to_their_base() {
        let mut d = Drive::new(4096);
        d.put(
            30,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "first.txt"),
        );
        d.put(31, Build::file().base(30).name(ROOT, 1, "second.txt"));
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(
            names(&read),
            vec![
                (30, ROOT, "first.txt".into()),
                (30 | 1 << 48, ROOT, "second.txt".into())
            ]
        );
    }

    #[test]
    fn names_keep_their_keys_when_an_extension_record_comes_first() {
        // The journal path puts the base record's names first.
        let mut d = Drive::new(4096);
        d.put(30, Build::file().base(31).name(ROOT, 1, "second.txt"));
        d.put(
            31,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "first.txt"),
        );
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(
            names(&read),
            vec![
                (31, ROOT, "first.txt".into()),
                (31 | 1 << 48, ROOT, "second.txt".into())
            ]
        );
    }

    #[test]
    fn an_extension_record_naming_a_base_far_past_the_table_is_dropped() {
        let mut d = Drive::new(4096);
        d.put(
            30,
            Build::file()
                .base(0x0000_FFFF_FFFF_0000)
                .name(ROOT, 1, "stray.txt"),
        );
        d.put(31, Build::file().standard(0, 0, 0).name(ROOT, 1, "ok.txt"));
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(names(&read), vec![(31, ROOT, "ok.txt".into())]);
    }

    #[test]
    fn a_read_asked_to_stop_gives_up() {
        let d = Drive::new(4096);
        let e = full_read_until(&d, ROOT, &LeftOut::default(), &|| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn a_read_of_one_folder_lists_what_is_below_it_alone() {
        let mut d = Drive::new(4096);
        d.put(20, Build::folder().standard(0, 0, 0).name(ROOT, 1, "Keep"));
        d.put(21, Build::folder().standard(0, 0, 0).name(20, 1, "deep"));
        d.put(22, Build::file().standard(0, 0, 0).name(21, 1, "x.txt"));
        d.put(23, Build::folder().standard(0, 0, 0).name(20, 1, "Skip"));
        d.put(24, Build::file().standard(0, 0, 0).name(23, 1, "out.txt"));
        d.put(25, Build::folder().standard(0, 0, 0).name(ROOT, 1, "Other"));
        // One name outside the folder and one inside it.
        d.put(
            26,
            Build::file()
                .standard(0, 0, 0)
                .name(25, 1, "linked.txt")
                .name(20, 1, "link.txt"),
        );
        d.put(27, Build::file().standard(0, 0, 0).name(ROOT, 1, "top.txt"));
        let skip = LeftOut::folders(&[vec!["skip".into()]]);
        let read = full_read_until(&d, 20, &skip, &|| false).unwrap();
        assert_eq!(
            names(&read),
            vec![
                (21, 20, "deep".into()),
                (22, 21, "x.txt".into()),
                (26 | 1 << 48, 20, "link.txt".into())
            ]
        );
    }

    #[test]
    fn a_shared_table_gives_each_folder_what_a_read_of_its_own_gives() {
        let mut d = Drive::new(4096);
        d.put(20, Build::folder().standard(0, 0, 0).name(ROOT, 1, "A"));
        d.put(21, Build::folder().standard(0, 0, 0).name(20, 1, "skip"));
        d.put(22, Build::file().standard(0, 0, 0).name(21, 1, "x.txt"));
        d.put(23, Build::folder().standard(0, 0, 0).name(ROOT, 1, "B"));
        // One name in each folder.
        d.put(
            24,
            Build::file()
                .standard(0, 0, 0)
                .name(20, 1, "a.txt")
                .name(23, 1, "b.txt"),
        );
        let skip = LeftOut::folders(&[vec!["skip".to_owned()]]);
        let none = LeftOut::default();
        let (one, two) = read_table(&d, &|| false).unwrap().share();
        let (two, three) = two.share();
        for (table, top, left_out) in [(one, 20, &skip), (two, 23, &none), (three, 20, &none)] {
            let alone = full_read_until(&d, top, left_out, &|| false).unwrap();
            assert!(!alone.entries.is_empty());
            assert_eq!(table.below(top, left_out).entries, alone.entries);
        }
    }

    #[cfg(windows)]
    #[test]
    fn listed_files_are_left_out_and_a_closed_folder_is_there_without_its_inside() {
        use std::path::Path;
        let mut d = Drive::new(4096);
        let mut put = |n, build: Build, parent, name: &str| {
            d.put(n, build.standard(0, 0, 0).name(parent, 1, name));
        };
        // What lies in a folder may come before it in the table.
        put(20, Build::file(), 25, "index.js");
        put(21, Build::folder(), ROOT, "code");
        put(22, Build::folder(), 21, ".git");
        put(23, Build::folder(), 22, "objects");
        put(24, Build::file(), 23, "aa");
        put(25, Build::folder(), 26, "x");
        put(26, Build::folder(), 21, "node_modules");
        put(27, Build::file(), ROOT, "pagefile.sys");
        put(28, Build::file(), 21, "pagefile.sys");
        put(29, Build::folder(), ROOT, "Windows");
        put(30, Build::folder(), 29, "temp");
        put(31, Build::file(), 30, "x.tmp");
        put(32, Build::file(), 29, "a.dll");
        let c = Path::new(r"C:\");
        let left_out = LeftOut {
            folders: Vec::new(),
            ignored: Ignored::new(c, c),
        };
        let read = full_read_until(&d, ROOT, &left_out, &|| false).unwrap();
        let listed: Vec<u64> = names(&read).into_iter().map(|e| e.0).collect();
        assert_eq!(listed, [21, 22, 28, 29, 32]);
    }

    #[test]
    fn excluded_folders_go_with_everything_inside() {
        let mut d = Drive::new(4096);
        d.put(20, Build::folder().standard(0, 0, 0).name(ROOT, 1, "Keep"));
        d.put(21, Build::folder().standard(0, 0, 0).name(ROOT, 1, "Skip"));
        d.put(22, Build::folder().standard(0, 0, 0).name(21, 1, "deep"));
        d.put(23, Build::file().standard(0, 0, 0).name(22, 1, "x.txt"));
        d.put(24, Build::file().standard(0, 0, 0).name(20, 1, "y.txt"));
        let read = full_read(&d, &[vec!["skip".into()]]).unwrap();
        assert_eq!(
            names(&read),
            vec![(20, ROOT, "Keep".into()), (24, 20, "y.txt".into())]
        );
    }

    #[test]
    fn of_two_folders_that_differ_in_case_the_one_named_is_excluded() {
        let mut d = Drive::new(4096);
        d.put(20, Build::folder().standard(0, 0, 0).name(ROOT, 1, "Old"));
        d.put(21, Build::folder().standard(0, 0, 0).name(ROOT, 1, "old"));
        let table = read_table(&d, &|| false).unwrap();
        let find =
            |name: &str, any| excluded_folders(&table.files, ROOT, &[vec![name.into()]], any);
        assert_eq!(find("Old", false), [20]);
        assert_eq!(find("old", false), [21]);
        assert!(find("OLD", false).is_empty());
        assert_eq!(find("OLD", true).len(), 1);
    }

    #[test]
    fn unnamed_folders_go_with_what_they_hold_and_are_counted() {
        let mut d = Drive::new(4096);
        d.put(
            20,
            Build::folder()
                .standard(0, 0, 0)
                .name_units(ROOT, 1, &[0xD800]),
        );
        d.put(
            21,
            Build::file().standard(0, 0, 0).name(20, 1, "inside.txt"),
        );
        d.put(
            22,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "fine.txt"),
        );
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(names(&read), vec![(22, ROOT, "fine.txt".into())]);
        assert_eq!(read.unnamed, 1);
    }

    #[test]
    fn damaged_records_are_counted_and_skipped() {
        let mut d = Drive::new(4096);
        d.put(20, Build::file().standard(0, 0, 0).name(ROOT, 1, "ok.txt"));
        d.put(
            21,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "torn.txt"),
        );
        d.tear(21);
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(names(&read), vec![(20, ROOT, "ok.txt".into())]);
        assert_eq!(read.damaged, 1);
    }

    #[test]
    fn a_bad_spot_is_passed_over() {
        for sector in [512, 4096] {
            let mut d = Drive::new(4096).with_sector(sector);
            for n in [20, 40, 41, 60, 4000] {
                let name = format!("{n}.txt");
                d.put(n, Build::file().standard(0, 0, 0).name(ROOT, 1, &name));
            }
            d.spoil(40);
            let read = full_read(&d, &[]).unwrap();
            let names: Vec<_> = read.entries.iter().map(|e| e.name.as_str()).collect();
            // Of 4 KB sectors, the four records in the bad one.
            if sector == 512 {
                assert_eq!(names, ["20.txt", "41.txt", "60.txt", "4000.txt"]);
                assert_eq!(read.damaged, 1);
            } else {
                assert_eq!(names, ["20.txt", "60.txt", "4000.txt"]);
                assert_eq!(read.damaged, 4);
            }
        }
    }

    #[test]
    fn a_drive_failing_all_over_is_not_read() {
        let mut d = Drive::new(4096);
        for n in 1000..1100 {
            d.spoil(n);
        }
        assert!(full_read(&d, &[]).is_err());
        // Gone after the first piece: its start cannot be read either.
        let mut d = Drive::new(4096);
        d.spoil(4000);
        d.gone_after_a_bad_spot = true;
        assert!(full_read(&d, &[]).is_err());
    }

    #[test]
    fn a_split_file_table_is_followed_through_its_pieces() {
        // The table in two pieces, the second found from an extension
        // record of record 0, as on a large, much used drive.
        let mut d = Drive::split(4096);
        d.put(
            40,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "early.txt"),
        );
        d.put(
            Drive::SPLIT_AT + 3,
            Build::file().standard(0, 0, 0).name(ROOT, 1, "late.txt"),
        );
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(
            names(&read),
            vec![
                (40, ROOT, "early.txt".into()),
                (Drive::SPLIT_AT + 3, ROOT, "late.txt".into())
            ]
        );
        assert_eq!(read.damaged, 0);
    }

    #[test]
    fn a_sector_size_of_4096_reads_the_same() {
        let mut d = Drive::new(4096).with_sector(4096);
        d.put(20, Build::file().standard(0, 0, 0).name(ROOT, 1, "a.txt"));
        let read = full_read(&d, &[]).unwrap();
        assert_eq!(names(&read), vec![(20, ROOT, "a.txt".into())]);
    }
}

//! Saving the index to one file and loading it back.
//!
//! The file is written next to its final place under a temporary name, made
//! durable, then renamed over the old one. A crash at any point leaves either
//! the old file or the new one, whole. A checksum over the whole file is
//! checked on load; a file that fails any check is refused, never trusted.
//!
//! After a short header the contents are compressed with LZ4, which
//! makes the file smaller and quicker to read back from a hard disk.
//!
//! Removed entries are left out when saving, so ids are renumbered.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use lz4_flex::frame::{FrameDecoder, FrameEncoder};
use rayon::prelude::*;

use crate::MAX_NAME_BYTES;
use crate::index::{Cell, Index};
use crate::keys::KeyTable;
use crate::volume::{Entry, TOP, VolumeData, VolumeId, VolumeInfo, VolumeState};

const MAGIC: &[u8; 8] = b"CSIDX\r\n\x1a";
/// Raised whenever the layout below changes.
const FORMAT: u32 = 2;
const FLAG_MASK: u8 = crate::volume::DIR | crate::volume::HIDDEN | crate::volume::SYSTEM;

#[derive(Debug)]
pub enum LoadError {
    /// No index file yet.
    Missing,
    Io(io::Error),
    /// Written by a different version of CenterSearch.
    Outdated {
        format: u32,
    },
    /// Damaged or not an index file. Rebuild from scratch.
    Corrupt(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no index file"),
            Self::Io(e) => write!(f, "index file could not be read: {e}"),
            Self::Outdated { format } => {
                write!(f, "index file has format {format}, expected {FORMAT}")
            }
            Self::Corrupt(what) => write!(f, "index file is damaged: {what}"),
        }
    }
}

impl std::error::Error for LoadError {}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

struct CrcWriter<W: Write> {
    inner: W,
    crc: crc32fast::Hasher,
}

impl<W: Write> CrcWriter<W> {
    fn bytes(&mut self, b: &[u8]) -> io::Result<()> {
        self.crc.update(b);
        self.inner.write_all(b)
    }
    fn u32(&mut self, v: u32) -> io::Result<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> io::Result<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn blob(&mut self, b: &[u8]) -> io::Result<()> {
        self.u32(b.len() as u32)?;
        self.bytes(b)
    }
}

impl Index {
    /// Writes the whole index to `path`, replacing any earlier file only once
    /// the new one is complete and on disk. Searches go on meanwhile; batches
    /// of changes wait. Hidden volumes are left out. One save at a time.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
        let cells: Vec<Arc<Cell>> = self
            .volumes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|c| !c.is_hidden())
            .cloned()
            .collect();
        // Holding each volume's writer lock keeps a batch from queueing for
        // the write lock, which would hold up searches until the save ends.
        let _writers: Vec<_> = cells
            .iter()
            .map(|c| c.writer.lock().unwrap_or_else(PoisonError::into_inner))
            .collect();
        let guards: Vec<RwLockReadGuard<'_, VolumeData>> = cells.iter().map(|c| c.read()).collect();

        let tmp = tmp_path(path);
        // A new file every time: a leftover one, possibly placed there by
        // someone else, would keep its owner and access list through the
        // rename.
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let placed = write_index(file, &guards).and_then(|()| fs::rename(&tmp, path));
        if placed.is_err() {
            // The reason of the failure is told, not that of this.
            let _ = fs::remove_file(&tmp);
        }
        placed?;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    }

    /// Reads an index written by [`Index::save`]. Run [`Index::check_orders`]
    /// afterwards.
    pub fn load(path: &Path) -> Result<Index, LoadError> {
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(LoadError::Missing),
            Err(e) => return Err(LoadError::Io(e)),
        };
        let len = file.metadata().map_err(LoadError::Io)?.len();
        if len < 12 + 8 {
            return Err(LoadError::Corrupt("file too short"));
        }
        let mut file = BufReader::with_capacity(1 << 20, file);
        let mut header = [0u8; 12];
        file.read_exact(&mut header)
            .map_err(|_| LoadError::Corrupt("file too short"))?;
        if &header[..8] != MAGIC {
            return Err(LoadError::Corrupt("not an index file"));
        }
        let format = u32::from_le_bytes(header[8..].try_into().expect("4 bytes"));
        if format != FORMAT {
            return Err(LoadError::Outdated { format });
        }
        let mut crc = crc32fast::Hasher::new();
        crc.update(&header);
        let mut r = CrcReader {
            inner: BufReader::with_capacity(
                1 << 16,
                FrameDecoder::new((&mut file).take(len - 12 - 8)),
            ),
            crc,
            budget: len.saturating_mul(MAX_GROWTH).saturating_add(1 << 20),
        };
        let count = r.count()?;
        if count > crate::MAX_VOLUMES {
            return Err(LoadError::Corrupt("too many volumes"));
        }
        let mut map = BTreeMap::new();
        for _ in 0..count {
            let data = read_volume(&mut r)?;
            if map
                .insert(data.info.id, Arc::new(Cell::new(data)))
                .is_some()
            {
                return Err(LoadError::Corrupt("volume listed twice"));
            }
        }
        let expected = r.crc.clone().finalize();
        let mut stored = [0u8; 4];
        r.inner
            .read_exact(&mut stored)
            .map_err(|_| LoadError::Corrupt("checksum missing"))?;
        if u32::from_le_bytes(stored) != expected {
            return Err(LoadError::Corrupt("checksum does not match"));
        }
        let mut more = [0u8; 1];
        if !matches!(r.inner.read(&mut more), Ok(0)) || r.inner.get_ref().get_ref().limit() != 0 {
            return Err(LoadError::Corrupt("unexpected bytes at the end"));
        }
        drop(r);
        let mut stored = [0u8; 8];
        file.read_exact(&mut stored)
            .map_err(|_| LoadError::Corrupt("length missing"))?;
        if u64::from_le_bytes(stored) != len {
            return Err(LoadError::Corrupt("file cut short or extended"));
        }
        Ok(Index {
            volumes: RwLock::new(map),
        })
    }
}

/// The whole index, written to `file` and on disk when this returns.
fn write_index(file: File, volumes: &[RwLockReadGuard<'_, VolumeData>]) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let mut crc = crc32fast::Hasher::new();
    let mut header = MAGIC.to_vec();
    header.extend_from_slice(&FORMAT.to_le_bytes());
    out.write_all(&header)?;
    crc.update(&header);
    let mut w = CrcWriter {
        inner: FrameEncoder::new(out),
        crc,
    };
    w.u32(volumes.len() as u32)?;
    for d in volumes {
        write_volume(&mut w, d)?;
    }
    let crc = w.crc.clone().finalize();
    w.inner.write_all(&crc.to_le_bytes())?;
    let mut file = w
        .inner
        .finish()
        .map_err(io::Error::other)?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    // The file's own length, stored last, shows a file cut short even
    // where the compressed data would still read back cleanly.
    let len = file.stream_position()? + 8;
    file.write_all(&len.to_le_bytes())?;
    file.sync_all()
}

fn write_volume<W: Write>(w: &mut CrcWriter<W>, d: &VolumeData) -> io::Result<()> {
    let info = &d.info;
    w.u32(info.id.0)?;
    w.blob(info.root.as_bytes())?;
    w.u32(info.separator as u32)?;
    w.blob(info.label.as_bytes())?;
    w.u64(info.root_key)?;
    w.blob(&d.cursor)?;
    let (state, last_seen) = match d.state {
        VolumeState::Online => (0u32, 0i64),
        VolumeState::Updating => (1, 0),
        VolumeState::Offline { last_seen } => (2, last_seen),
    };
    w.u32(state)?;
    w.u64(last_seen as u64)?;
    w.u32(u32::from(d.lookup.is_some()))?;

    // Live entries get new ids 0, 1, 2, ... in their current order.
    let mut map = vec![TOP; d.entries.len()];
    let mut next = 0u32;
    for (id, e) in d.entries.iter().enumerate() {
        if !e.is_dead() {
            map[id] = next;
            next += 1;
        }
    }
    let remap = |id: u32| if id == TOP { TOP } else { map[id as usize] };

    w.u32(next)?;
    let mut buf = Vec::with_capacity(39 + crate::MAX_NAME_BYTES);
    for (id, e) in d.entries.iter().enumerate() {
        if e.is_dead() {
            continue;
        }
        // One write per entry, laid out as `read_volume` reads it.
        let name = d.name(id as u32).as_bytes();
        buf.clear();
        buf.extend_from_slice(&{ e.key }.to_le_bytes());
        buf.extend_from_slice(&{ e.size }.to_le_bytes());
        buf.extend_from_slice(&{ e.modified }.to_le_bytes());
        buf.extend_from_slice(&{ e.created }.to_le_bytes());
        buf.extend_from_slice(&remap(e.parent).to_le_bytes());
        buf.push(e.flags & FLAG_MASK);
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(name);
        w.bytes(&buf)?;
    }

    let waiting: Vec<(u32, u64)> = d
        .waiting
        .iter()
        .filter_map(|(&c, &k)| {
            let c = remap(c);
            (c != TOP).then_some((c, k))
        })
        .collect();
    w.u32(waiting.len() as u32)?;
    for (c, k) in waiting {
        w.u32(c)?;
        w.u64(k)?;
    }

    for stored in &d.lists {
        let list: Vec<u32> = stored
            .iter()
            .map(|&id| remap(id))
            .filter(|&id| id != TOP)
            .collect();
        w.u32(list.len() as u32)?;
        for id in list {
            w.u32(id)?;
        }
    }

    let order: Vec<u32> = d
        .folder_order
        .iter()
        .map(|&id| remap(id))
        .filter(|&id| id != TOP)
        .collect();
    w.u32(order.len() as u32)?;
    for id in order {
        w.u32(id)?;
    }
    Ok(())
}

/// Memory reserved up front for a list read from the file. Longer lists grow
/// as their items actually arrive, so a damaged count cannot reserve memory
/// the file does not back.
const RESERVE_LIMIT: usize = 1 << 20;

/// The most the contents may grow when decompressed, against the file's
/// size. Real index files grow about 1.5 times; LZ4 allows up to about 250,
/// so without this a small damaged file could take gigabytes of memory.
const MAX_GROWTH: u64 = 16;

struct CrcReader<R: Read> {
    inner: R,
    crc: crc32fast::Hasher,
    /// Decompressed bytes still allowed.
    budget: u64,
}

impl<R: Read> CrcReader<R> {
    fn bytes(&mut self, buf: &mut [u8]) -> Result<(), LoadError> {
        self.budget = self
            .budget
            .checked_sub(buf.len() as u64)
            .ok_or(LoadError::Corrupt("contents larger than the file allows"))?;
        self.inner
            .read_exact(buf)
            .map_err(|_| LoadError::Corrupt("damaged or ends too early"))?;
        self.crc.update(buf);
        Ok(())
    }
    fn u32(&mut self) -> Result<u32, LoadError> {
        let mut b = [0; 4];
        self.bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, LoadError> {
        let mut b = [0; 8];
        self.bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    /// `count` numbers read in blocks, since one read per number is slow.
    fn u32s(&mut self, count: usize) -> Result<Vec<u32>, LoadError> {
        let mut out = Vec::with_capacity(count.min(RESERVE_LIMIT));
        let mut buf = vec![0u8; 4 * count.min(1 << 16)];
        let mut left = count;
        while left > 0 {
            let take = left.min(1 << 16);
            self.bytes(&mut buf[..4 * take])?;
            let (numbers, rest) = buf[..4 * take].as_chunks::<4>();
            debug_assert!(rest.is_empty());
            out.extend(numbers.iter().map(|&b| u32::from_le_bytes(b)));
            left -= take;
        }
        Ok(out)
    }
    fn count(&mut self) -> Result<usize, LoadError> {
        Ok(self.u32()? as usize)
    }
    fn blob(&mut self, max: usize) -> Result<Vec<u8>, LoadError> {
        let n = self.count()?;
        if n > max {
            return Err(LoadError::Corrupt("field too long"));
        }
        let mut v = vec![0; n];
        self.bytes(&mut v)?;
        Ok(v)
    }
    fn text(&mut self, max: usize) -> Result<String, LoadError> {
        String::from_utf8(self.blob(max)?).map_err(|_| LoadError::Corrupt("text not UTF-8"))
    }
}

fn read_volume<R: Read>(r: &mut CrcReader<R>) -> Result<VolumeData, LoadError> {
    let id = VolumeId(r.u32()?);
    let root = r.text(crate::MAX_ROOT_BYTES)?;
    let separator = char::from_u32(r.u32()?).ok_or(LoadError::Corrupt("bad separator"))?;
    let label = r.text(crate::MAX_LABEL_BYTES)?;
    let root_key = r.u64()?;
    let mut d = VolumeData::new(VolumeInfo {
        id,
        root,
        separator,
        label,
        root_key,
    });
    d.cursor = r.blob(crate::MAX_CURSOR_BYTES)?;
    let state = r.u32()?;
    let last_seen = r.u64()? as i64;
    d.state = match state {
        0 => VolumeState::Online,
        1 => VolumeState::Updating,
        2 => VolumeState::Offline { last_seen },
        _ => return Err(LoadError::Corrupt("unknown volume state")),
    };
    let lookup = match r.u32()? {
        0 => false,
        1 => true,
        _ => return Err(LoadError::Corrupt("unknown lookup setting")),
    };

    let n = r.count()?;
    let mut parents = Vec::with_capacity(n.min(RESERVE_LIMIT));
    let mut pairs = Vec::with_capacity(n.min(RESERVE_LIMIT));
    // Read each entry's fixed part in one go: many tiny reads, each feeding
    // the checksum, make loading several times slower.
    let mut fixed = [0u8; 39];
    let mut name_buf = vec![0u8; MAX_NAME_BYTES];
    for _ in 0..n {
        r.bytes(&mut fixed)?;
        let u64_at = |i: usize| u64::from_le_bytes(fixed[i..i + 8].try_into().expect("8 bytes"));
        let key = u64_at(0);
        let size = u64_at(8);
        let modified = u64_at(16) as i64;
        let created = u64_at(24) as i64;
        let parent = u32::from_le_bytes(fixed[32..36].try_into().expect("4 bytes"));
        let flags = fixed[36];
        if flags & !FLAG_MASK != 0 {
            return Err(LoadError::Corrupt("unknown entry flags"));
        }
        let len = u16::from_le_bytes([fixed[37], fixed[38]]) as usize;
        if len == 0 || len > MAX_NAME_BYTES {
            return Err(LoadError::Corrupt("bad name length"));
        }
        r.bytes(&mut name_buf[..len])?;
        let name = std::str::from_utf8(&name_buf[..len])
            .map_err(|_| LoadError::Corrupt("name not UTF-8"))?;
        if name.contains(d.info.separator) || name.contains('\0') || key == d.info.root_key {
            return Err(LoadError::Corrupt("entry not allowed"));
        }
        if !d.names.has_room() {
            return Err(LoadError::Corrupt("too many names"));
        }
        let s = d.store_name(name);
        let id = d.entries.push(Entry {
            key,
            size,
            modified,
            created,
            name: s.at,
            parent: TOP,
            name_len: s.len,
            flags: flags | s.ascii,
        });
        d.set_fold(id, s.fold);
        pairs.push((key, id));
        parents.push(parent);
    }
    d.keys = KeyTable::from_pairs(pairs).map_err(|_| LoadError::Corrupt("key listed twice"))?;
    let bad_parent = parents
        .par_iter()
        .any(|&p| p != TOP && (p as usize >= n || !d.entries.get(p).is_dir()));
    if bad_parent {
        return Err(LoadError::Corrupt("parent out of range or not a folder"));
    }
    for (id, parent) in parents.into_iter().enumerate() {
        d.entries.get_mut(id as u32).parent = parent;
    }
    check_chains(&mut d, n)?;

    let waiting = r.count()?;
    for _ in 0..waiting {
        let c = r.u32()?;
        let k = r.u64()?;
        if c as usize >= n || d.entries.get(c).parent != TOP {
            return Err(LoadError::Corrupt("bad waiting entry"));
        }
        d.waiting.insert(c, k);
        d.orphans.entry(k).or_default().push(c);
    }

    for stored in &mut d.lists {
        let len = r.count()?;
        if len != n {
            return Err(LoadError::Corrupt("sorted list incomplete"));
        }
        let list = r.u32s(len)?;
        let mut seen = vec![false; n];
        for &id in &list {
            let slot = seen
                .get_mut(id as usize)
                .ok_or(LoadError::Corrupt("list id out of range"))?;
            if std::mem::replace(slot, true) {
                return Err(LoadError::Corrupt("list id twice"));
            }
        }
        *stored = list;
    }

    let folders = r.count()?;
    let mut seen = vec![false; n];
    let order = r.u32s(folders)?;
    for &id in &order {
        let slot = seen
            .get_mut(id as usize)
            .ok_or(LoadError::Corrupt("folder id out of range"))?;
        if std::mem::replace(slot, true) || !d.entries.get(id).is_dir() {
            return Err(LoadError::Corrupt("bad folder order"));
        }
    }
    d.ranks = VolumeData::ranks_from(&order);
    let dirs = (0..n as u32)
        .filter(|&id| d.entries.get(id).is_dir())
        .count();
    if order.len() != dirs {
        return Err(LoadError::Corrupt("folder order incomplete"));
    }
    d.folder_order = order;
    // Not sorted for sure until `Index::check_orders` has looked.
    d.order_checked = false;
    // The lookup is not stored: built again, so it is never trusted.
    if lookup {
        d.lookup = Some(d.full_lookup());
    }
    // The lists' order is checked by `Index::check_orders`, after loading.
    Ok(d)
}

/// Refuses parent chains that loop. An entry deeper than any folder chain
/// the index follows is shown at the drive's top instead, waiting for its
/// folder as if it had not arrived. Each entry is walked at most once.
fn check_chains(d: &mut VolumeData, n: usize) -> Result<(), LoadError> {
    // 0: not seen, ON_WALK: on the current walk, else depth + 1.
    const ON_WALK: u16 = u16::MAX;
    const _: () = assert!(crate::volume::MAX_DEPTH < ON_WALK as usize);
    let mut depth = vec![0u16; n];
    let mut walk = Vec::new();
    for start in 0..n as u32 {
        let mut cur = start;
        while cur != TOP && depth[cur as usize] == 0 {
            depth[cur as usize] = ON_WALK;
            walk.push(cur);
            cur = d.entries.get(cur).parent;
        }
        let mut below = if cur == TOP {
            0
        } else if depth[cur as usize] == ON_WALK {
            return Err(LoadError::Corrupt("folder inside itself"));
        } else {
            depth[cur as usize] as usize
        };
        for id in walk.drain(..).rev() {
            below += 1;
            if below > crate::volume::MAX_DEPTH {
                let key = d.entries.get(d.entries.get(id).parent).key;
                d.entries.get_mut(id).parent = TOP;
                d.waiting.insert(id, key);
                d.orphans.entry(key).or_default().push(id);
                below = 1;
            }
            depth[id as usize] = below as u16;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::{Change, NewEntry, SORT_KEYS, SortKey};
    use crate::{Index, Row, SearchRequest};

    fn entry(key: u64, parent: u64, name: &str, is_dir: bool) -> NewEntry {
        NewEntry {
            key,
            parent,
            name: name.into(),
            size: key * 7 % 1000,
            modified: (key * 13 % 500) as i64,
            created: 0,
            is_dir,
            hidden: false,
            system: false,
        }
    }

    fn empty() -> Index {
        let index = Index::new();
        index
            .add_volume(VolumeInfo {
                id: VolumeId(1),
                root: "/".into(),
                separator: '/',
                label: "root".into(),
                root_key: 0,
            })
            .unwrap();
        index
    }

    fn sample() -> Index {
        let index = empty();
        let mut changes = Vec::new();
        for f in 1..=40u64 {
            let parent = f / 3;
            changes.push(Change::Upsert(entry(
                f,
                parent,
                &format!("dir {}", f * 17 % 23),
                true,
            )));
        }
        for k in 100..600u64 {
            let name = format!("file {}", k * 31 % 97);
            changes.push(Change::Upsert(entry(k, k % 40 + 1, &name, false)));
        }
        index.apply(VolumeId(1), changes).unwrap();
        index
    }

    fn rows(index: &Index, sort: SortKey) -> Vec<Row> {
        let mut req = SearchRequest::text("");
        req.sort = sort;
        req.end = 10_000;
        index.search(&req).rows
    }

    /// A new empty folder for one test.
    fn empty_dir(name: &str) -> PathBuf {
        let name = format!("cs-index-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_failed_save_leaves_no_file_behind() {
        let dir = empty_dir("failed-save");
        // A folder is where the index should go: the new file cannot take
        // its place.
        let path = dir.join("index.bin");
        fs::create_dir_all(path.join("in the way")).unwrap();
        assert!(sample().save(&path).is_err());
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["index.bin"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_naming_too_many_volumes_is_refused() {
        let mut crc = crc32fast::Hasher::new();
        let mut file = MAGIC.to_vec();
        file.extend_from_slice(&FORMAT.to_le_bytes());
        crc.update(&file);
        let mut w = CrcWriter {
            inner: FrameEncoder::new(file),
            crc,
        };
        w.u32(crate::MAX_VOLUMES as u32 + 1).unwrap();
        let mut file = w.inner.finish().unwrap();
        file.extend_from_slice(&[0; 8]);
        let dir = empty_dir("many-volumes");
        let path = dir.join("index.bin");
        fs::write(&path, file).unwrap();
        let refused = Index::load(&path).err().unwrap();
        assert!(matches!(refused, LoadError::Corrupt("too many volumes")));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// While a batch is being placed, the folder test checks the folders'
    /// own paths and gives what the sorted folder order gives.
    #[test]
    fn the_folder_test_while_a_batch_is_placed_matches_the_sorted_one() {
        let index = sample();
        let cell = index.cell(VolumeId(1)).unwrap();
        let mut asked: Vec<Vec<u8>> = rows(&index, SortKey::Path)
            .into_iter()
            .filter(|r| r.is_dir)
            .map(|r| {
                let mut p = r.folder.clone();
                if !p.ends_with('/') {
                    p.push('/');
                }
                p.push_str(&r.name);
                let mut f = crate::fold::fold(&p);
                f.push(b'/');
                f
            })
            .collect();
        asked.extend([b"/".to_vec(), b"/nosuch/".to_vec(), b"/dir 1".to_vec()]);
        let inside = |b: &crate::volume::Below| -> Vec<u32> {
            let d = cell.read();
            (0..d.entries.len() as u32)
                .filter(|&id| !d.entry(id).is_dead())
                .filter(|&id| d.view_below(id, std::slice::from_ref(b)).below(0))
                .collect()
        };
        let mut found = 0;
        for prefix in &asked {
            let sorted = cell.read().below(prefix);
            // Placing a batch: the folder order may be behind.
            {
                let mut d = cell.data.write().unwrap();
                d.settling = true;
                d.folder_order.reverse();
            }
            let placed = cell.read().below(prefix);
            {
                let mut d = cell.data.write().unwrap();
                d.settling = false;
                d.folder_order.reverse();
            }
            let ids = inside(&sorted);
            found += ids.len();
            assert_eq!(ids, inside(&placed), "{}", String::from_utf8_lossy(prefix));
        }
        assert!(found > 0);
    }

    /// After a load, until the orders are checked, the folder test does not
    /// trust the saved folder order.
    #[test]
    fn the_folder_test_before_the_orders_are_checked_matches_after() {
        let index = sample();
        let asked: Vec<Vec<u8>> = rows(&index, SortKey::Path)
            .into_iter()
            .filter(|r| r.is_dir)
            .map(|r| {
                let mut p = r.folder.clone();
                if !p.ends_with('/') {
                    p.push('/');
                }
                p.push_str(&r.name);
                let mut f = crate::fold::fold(&p);
                f.push(b'/');
                f
            })
            .collect();
        index
            .cell(VolumeId(1))
            .unwrap()
            .data
            .write()
            .unwrap()
            .folder_order
            .reverse();
        let path = temp("folder-test-unchecked");
        index.save(&path).unwrap();
        let loaded = Index::load(&path).unwrap();
        let inside = |index: &Index, prefix: &[u8]| -> Vec<u32> {
            let cell = index.cell(VolumeId(1)).unwrap();
            let d = cell.read();
            let b = d.below(prefix);
            (0..d.entries.len() as u32)
                .filter(|&id| !d.entry(id).is_dead())
                .filter(|&id| d.view_below(id, std::slice::from_ref(&b)).below(0))
                .collect()
        };
        let compacted = loaded.cell(VolumeId(1)).unwrap().read().compacted();
        assert!(!compacted.order_checked, "compacting checks no order");
        let before: Vec<Vec<u32>> = asked.iter().map(|p| inside(&loaded, p)).collect();
        assert!(loaded.check_orders() > 0);
        let after: Vec<Vec<u32>> = asked.iter().map(|p| inside(&loaded, p)).collect();
        assert_eq!(before, after);
        assert!(after.iter().any(|ids| !ids.is_empty()));
    }

    /// Under the small test folder, as the integration tests' `test_dir`.
    fn temp(name: &str) -> PathBuf {
        let base = test_folders::small();
        let dir = base.join("unit").join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.join("index.bin")
    }

    #[test]
    fn lists_saved_out_of_order_are_sorted_again_on_load() {
        let index = sample();
        let want: Vec<Vec<Row>> = SORT_KEYS.iter().map(|&k| rows(&index, k)).collect();
        {
            let cell = index.cell(VolumeId(1)).unwrap();
            let mut d = cell.data.write().unwrap();
            for list in d.lists.iter_mut() {
                list.reverse();
            }
            d.folder_order.reverse();
        }
        assert_ne!(rows(&index, SortKey::Name), want[0]);
        let path = temp("reordered");
        index.save(&path).unwrap();
        let loaded = Index::load(&path).unwrap();
        assert_eq!(loaded.check_orders(), 5);
        assert_eq!(loaded.check_orders(), 0);
        for (k, w) in SORT_KEYS.iter().zip(&want) {
            assert_eq!(&rows(&loaded, *k), w, "{k:?}");
        }
    }

    /// Saves `index` after `spoil` changes its data directly, then loads.
    fn spoiled(
        name: &str,
        index: &Index,
        spoil: impl FnOnce(&mut VolumeData),
    ) -> Result<Index, LoadError> {
        {
            let cell = index.cell(VolumeId(1)).unwrap();
            let mut d = cell.data.write().unwrap();
            spoil(&mut d);
        }
        let path = temp(name);
        index.save(&path).unwrap();
        Index::load(&path)
    }

    #[test]
    fn files_with_impossible_parents_are_refused() {
        // A file holding an entry.
        let r = spoiled("parent-file", &sample(), |d| {
            let (f, id) = (d.keys.get(100).unwrap(), d.keys.get(101).unwrap());
            d.entries.get_mut(id).parent = f;
        });
        assert!(matches!(r, Err(LoadError::Corrupt(_))));
        // A folder inside its own child.
        let r = spoiled("loop", &sample(), |d| {
            let (a, b) = (d.keys.get(1).unwrap(), d.keys.get(3).unwrap());
            assert_eq!({ d.entries.get(b).parent }, a);
            d.entries.get_mut(a).parent = b;
        });
        assert!(matches!(r, Err(LoadError::Corrupt("folder inside itself"))));
        // An entry waiting for its folder while placed inside another.
        let r = spoiled("waiting", &sample(), |d| {
            let id = d.keys.get(101).unwrap();
            d.waiting.insert(id, 999);
        });
        assert!(matches!(r, Err(LoadError::Corrupt("bad waiting entry"))));
    }

    /// Entries of a made-up drive: folders first, in rising key order.
    fn tree(folders: u64, files: u64, seed: u64) -> Vec<NewEntry> {
        let mut x = seed;
        let mut next = move |n: u64| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (x >> 33) % n
        };
        let words = [
            "Alpha",
            "beta",
            "GAMMA",
            "d\u{E9}lta",
            "\u{C9}cho",
            "zulu",
            "Beta",
        ];
        let mut out = Vec::new();
        for k in 1..=folders {
            let parent = if k < 8 { 0 } else { 1 + next(k - 1) };
            let name = format!("{} {}", words[next(7) as usize], next(50));
            out.push(entry(k, parent, &name, true));
        }
        for k in 0..files {
            let name = format!(
                "{} {}.{}",
                words[next(7) as usize],
                next(30),
                ["txt", "PDF", "j\u{E9}"][next(3) as usize]
            );
            out.push(entry(10_000 + k, 1 + next(folders), &name, false));
        }
        out
    }

    /// Every kept list and the folder order equal a sort from scratch.
    fn assert_exact(index: &Index, when: &str) {
        let cell = index.cell(VolumeId(1)).unwrap();
        let d = cell.data.read().unwrap();
        assert!(!d.settling, "{when}: still settling");
        let order = d.full_folder_order();
        assert_eq!(d.folder_order, order, "{when}: folder order");
        let ranks = VolumeData::ranks_from(&order);
        for key in SORT_KEYS {
            assert_eq!(
                d.lists[key.kept()],
                d.full_sort(key, &ranks),
                "{when}: {key:?}"
            );
        }
    }

    #[test]
    fn small_batches_give_exactly_a_sort_from_scratch() {
        let index = empty();
        index
            .apply(
                VolumeId(1),
                tree(400, 6_000, 3)
                    .into_iter()
                    .map(Change::Upsert)
                    .collect(),
            )
            .unwrap();
        assert_exact(&index, "start");
        let mut x = 11u64;
        let mut next = move |n: u64| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (x >> 33) % n
        };
        let mut new_key = 100_000u64;
        for round in 0..120 {
            let mut batch = Vec::new();
            for _ in 0..1 + next(4) {
                let f = 1 + next(400);
                let to = if next(5) == 0 { 0 } else { 1 + next(400) };
                match next(8) {
                    // Renamed, or only its case changed.
                    0 => batch.push(Change::Upsert(entry(f, to, &format!("R{round}"), true))),
                    1 => batch.push(Change::Upsert(entry(f, to, &format!("r{round}"), true))),
                    // Removed, perhaps added again in the same batch.
                    2 => {
                        batch.push(Change::Remove { key: f });
                        if next(2) == 0 {
                            batch.push(Change::Upsert(entry(f, to, "back", true)));
                        }
                    }
                    // Children first, then their new folder, then a move
                    // of an existing folder into it.
                    3 => {
                        let a = new_key;
                        new_key += 3;
                        batch.push(Change::Upsert(entry(a + 1, a, "kid", true)));
                        batch.push(Change::Upsert(entry(a + 2, a + 1, "kid.txt", false)));
                        batch.push(Change::Upsert(entry(a, to, "new", true)));
                        batch.push(Change::Upsert(entry(f, a, "moved in", true)));
                    }
                    // A folder becomes a file, or a file a folder.
                    4 => batch.push(Change::Upsert(entry(f, to, "flip", next(2) == 0))),
                    // Two nested moves at once.
                    5 => {
                        let g = 1 + next(400);
                        batch.push(Change::Upsert(entry(f, to, "outer", true)));
                        batch.push(Change::Upsert(entry(g, f, "inner", true)));
                    }
                    // A file moved or renamed.
                    _ => batch.push(Change::Upsert(entry(
                        10_000 + next(6_000),
                        f,
                        "file.txt",
                        false,
                    ))),
                }
            }
            index.apply(VolumeId(1), batch).unwrap();
            assert_exact(&index, &format!("round {round}"));
        }
    }

    #[test]
    fn a_change_of_case_keeps_a_folder_and_its_contents_in_place() {
        let index = empty();
        let mut batch = vec![
            Change::Upsert(entry(1, 0, "Foo", true)),
            Change::Upsert(entry(2, 0, "\u{C9}t\u{E9}", true)),
            Change::Upsert(entry(3, 1, "inner", true)),
            Change::Upsert(entry(4, 3, "a.txt", false)),
            Change::Upsert(entry(5, 2, "b.txt", false)),
        ];
        batch.extend((0..300).map(|k| Change::Upsert(entry(100 + k, 0, &format!("f{k}"), false))));
        index.apply(VolumeId(1), batch).unwrap();
        for (key, name) in [(1, "FOO"), (2, "\u{E9}t\u{E9}"), (1, "foo")] {
            index
                .apply(VolumeId(1), vec![Change::Upsert(entry(key, 0, name, true))])
                .unwrap();
            assert_exact(&index, name);
        }
        let folder = |text: &str| {
            let mut req = SearchRequest::text(text);
            req.end = 10;
            index.search(&req).rows[0].folder.clone()
        };
        assert_eq!(folder("a.txt"), "/foo/inner");
        assert_eq!(folder("b.txt"), "/\u{E9}t\u{E9}");
    }

    #[test]
    fn folders_nested_too_deep_wait_at_the_top() {
        let index = empty();
        let count = crate::volume::MAX_DEPTH as u64 + 1;
        let changes = (1..=count)
            .map(|k| Change::Upsert(entry(k, 0, &format!("d{k}"), true)))
            .collect();
        index.apply(VolumeId(1), changes).unwrap();
        let path = temp("deep");
        {
            // Chain each folder into the one before. `apply` would refuse
            // this depth, so it is set directly.
            let cell = index.cell(VolumeId(1)).unwrap();
            let mut d = cell.data.write().unwrap();
            for k in 2..count {
                let (id, parent) = (d.keys.get(k).unwrap(), d.keys.get(k - 1).unwrap());
                d.entries.get_mut(id).parent = parent;
            }
        }
        let folder_of = |index: &Index, k: u64| {
            let mut req = SearchRequest::text(&format!("d{k}"));
            req.end = 10;
            let rows = index.search(&req).rows;
            rows.into_iter()
                .find(|r| r.name == format!("d{k}"))
                .unwrap()
                .folder
        };
        let deepest = |index: &Index| folder_of(index, count);
        // MAX_DEPTH deep is still followed: the last folder of the chain
        // sits under all the others.
        index.save(&path).unwrap();
        let loaded = Index::load(&path).unwrap();
        let path_of_last = folder_of(&loaded, count - 1);
        assert_eq!(path_of_last.matches('/').count(), count as usize - 2);
        assert!(path_of_last.ends_with(&format!("/d{}", count - 2)));
        {
            let cell = index.cell(VolumeId(1)).unwrap();
            let mut d = cell.data.write().unwrap();
            let (id, parent) = (d.keys.get(count).unwrap(), d.keys.get(count - 1).unwrap());
            d.entries.get_mut(id).parent = parent;
        }
        assert!(deepest(&index).len() > crate::volume::MAX_DEPTH);
        index.save(&path).unwrap();
        let loaded = Index::load(&path).unwrap();
        loaded.check_orders();
        assert_eq!(loaded.len(), index.len());
        assert_eq!(deepest(&loaded), "/");
        assert_exact(&loaded, "deep chain loaded");
        {
            // It waits for its folder's key, as if that had not arrived.
            let cell = loaded.cell(VolumeId(1)).unwrap();
            let d = cell.data.read().unwrap();
            let id = d.keys.get(count).unwrap();
            assert_eq!(d.waiting.get(&id), Some(&(count - 1)));
        }
        // Two folders inside it: it needs three levels of room.
        loaded
            .apply(
                VolumeId(1),
                vec![
                    Change::Upsert(entry(count + 1, count, "x", true)),
                    Change::Upsert(entry(count + 2, count + 1, "y", true)),
                ],
            )
            .unwrap();
        // A folder above moves up two levels: still one too few.
        loaded
            .apply(VolumeId(1), vec![Change::Upsert(entry(3, 0, "d3", true))])
            .unwrap();
        assert_eq!(deepest(&loaded), "/");
        // Two more: it fits again and goes back into its folder.
        loaded
            .apply(VolumeId(1), vec![Change::Upsert(entry(5, 0, "d5", true))])
            .unwrap();
        assert!(deepest(&loaded).ends_with(&format!("/d{}", count - 1)));
        assert!(deepest(&loaded).starts_with("/d5/d6/"));
        let mut req = SearchRequest::text("y");
        req.end = 1_000;
        let rows = loaded.search(&req).rows;
        let y = rows.iter().find(|r| r.name == "y").unwrap();
        // d5 to the last of the chain, then x: MAX_DEPTH - 2 folders.
        assert_eq!(y.folder.matches('/').count(), crate::volume::MAX_DEPTH - 2);
        assert!(y.folder.ends_with(&format!("/d{count}/x")));
        assert_exact(&loaded, "deep chain moved up");
        let cell = loaded.cell(VolumeId(1)).unwrap();
        let d = cell.data.read().unwrap();
        assert!(d.waiting.is_empty() && d.orphans.is_empty());
    }

    #[test]
    fn deep_click_sorted_rows_stay_exact_while_a_batch_settles() {
        use crate::SortKey;
        let index = empty();
        let batch = (0..3_000u64)
            .map(|k| {
                let ext = ["a", "B", "c"][k as usize % 3];
                let mut e = entry(10 + k, 0, &format!("f{}.{ext}", k % 50), false);
                e.created = (k % 7) as i64;
                e.hidden = k % 4 == 0;
                Change::Upsert(e)
            })
            .collect();
        index.apply(VolumeId(1), batch).unwrap();
        {
            // A batch applied, its lists not yet installed.
            let cell = index.cell(VolumeId(1)).unwrap();
            let mut d = cell.data.write().unwrap();
            let mut fresh = entry(5, 0, "new.a", false);
            fresh.created = i64::MIN;
            let _ = d.apply_changes(vec![
                Change::Upsert(fresh),
                Change::Upsert(entry(10, 0, "zz.c", false)),
            ]);
            assert!(d.settling);
        }
        let window = |sort, descending, start: u32, end: u32| {
            let mut req = SearchRequest::text("");
            req.sort = sort;
            req.descending = descending;
            req.start = start;
            req.end = end;
            index.search(&req).rows
        };
        for sort in [SortKey::Created, SortKey::Extension, SortKey::Attributes] {
            for descending in [false, true] {
                // Small windows, each sorted by comparing entries.
                let mut want = Vec::new();
                for start in (0..3_001).step_by(500) {
                    want.extend(window(sort, descending, start, start + 500));
                }
                assert_eq!(want.len(), 3_001);
                for start in [0u32, 1_500, 2_990] {
                    let got = window(sort, descending, start, start + 1_100);
                    let to = (start as usize + 1_100).min(3_001);
                    assert_eq!(got, want[start as usize..to], "{sort:?} {descending}");
                }
            }
        }
    }

    #[test]
    fn a_folder_refused_inside_itself_returns_once_that_is_undone() {
        let index = empty();
        let batch = vec![
            Change::Upsert(entry(1, 0, "a", true)),
            Change::Upsert(entry(2, 1, "b", true)),
            Change::Upsert(entry(3, 1, "f.txt", false)),
        ];
        index.apply(VolumeId(1), batch).unwrap();
        let folder = |text: &str| {
            let mut req = SearchRequest::text(text);
            req.end = 10;
            let rows = index.search(&req).rows;
            rows.into_iter().find(|r| r.name == text).unwrap().folder
        };
        // "a" reported inside its own child "b": shown at the top.
        index
            .apply(VolumeId(1), vec![Change::Upsert(entry(1, 2, "a", true))])
            .unwrap();
        assert_eq!(folder("a"), "/");
        assert_eq!(folder("b"), "/a");
        assert_exact(&index, "refused");
        // "b" moves to the top: "a" now fits inside it, with its contents.
        index
            .apply(VolumeId(1), vec![Change::Upsert(entry(2, 0, "b", true))])
            .unwrap();
        assert_eq!(folder("b"), "/");
        assert_eq!(folder("a"), "/b");
        assert_eq!(folder("f.txt"), "/b/a");
        assert_exact(&index, "returned");
    }
}

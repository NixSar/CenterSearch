//! One volume or share: its entries, their names, and the sorted lists.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use memchr::memmem::Finder;
use rayon::prelude::*;

use crate::MAX_NAME_BYTES;
use crate::chunk::{Arena, CHUNK, ChunkVec};
use crate::fold;
use crate::keys::KeyTable;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VolumeId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    pub id: VolumeId,
    /// Shown in front of every path: `C:\`, `/home`, `\\nas\photos`.
    pub root: String,
    /// Path separator for this volume.
    pub separator: char,
    /// Name shown to the user, for example the share label.
    pub label: String,
    /// The key the indexer uses for the volume's top folder. Entries whose
    /// parent is this key sit directly under `root`.
    pub root_key: u64,
}

/// A file or folder as an indexer reports it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NewEntry {
    /// Unique per name within the volume, chosen by the indexer.
    pub key: u64,
    /// Key of the containing folder, or the volume's `root_key`.
    pub parent: u64,
    pub name: String,
    pub size: u64,
    /// Seconds since 1970-01-01 00:00 UTC.
    pub modified: i64,
    pub created: i64,
    pub is_dir: bool,
    pub hidden: bool,
    pub system: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Add an entry, or replace the one with the same key.
    Upsert(NewEntry),
    /// Remove one entry. What a removed folder held waits for a folder with
    /// the same key to come back.
    Remove { key: u64 },
    /// Remove an entry and, for a folder, everything inside it.
    RemoveTree { key: u64 },
}

/// Whether a volume's drive is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VolumeState {
    /// Present and kept current.
    #[default]
    Online,
    /// Present; a fresh scan is under way. The entries are the last known
    /// ones until it finishes.
    Updating,
    /// Not present. The entries are the last known ones.
    Offline {
        /// Seconds since 1970-01-01 00:00 UTC.
        last_seen: i64,
    },
}

/// What one batch of changes did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    /// Changes refused: empty or overlong name, a name holding the volume's
    /// separator or a zero byte, an entry using the root key or naming
    /// itself as its folder, or no room left for names (4 GB per volume).
    pub rejected: usize,
}

/// Orders of search results. Name, path, size and date modified are kept
/// sorted at all times; the others are sorted when asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    /// By containing folder's path, then name.
    Path,
    Size,
    Modified,
    Created,
    /// The part of the name after the last dot; folders have none.
    Extension,
    /// Folder, hidden and system flags.
    Attributes,
}

/// The orders kept sorted at all times, in slot order.
pub(crate) const SORT_KEYS: [SortKey; 4] = [
    SortKey::Name,
    SortKey::Path,
    SortKey::Size,
    SortKey::Modified,
];

impl SortKey {
    /// Where this order's kept list is, if it has one.
    pub(crate) fn slot(self) -> Option<usize> {
        match self {
            Self::Name => Some(0),
            Self::Path => Some(1),
            Self::Size => Some(2),
            Self::Modified => Some(3),
            Self::Created | Self::Extension | Self::Attributes => None,
        }
    }

    pub(crate) fn kept(self) -> usize {
        self.slot().expect("order has a kept list")
    }
}

/// Up to this many rows, an order without a kept list is sorted by
/// comparing entries directly; past it, by numbering every match. Measured
/// at 4.8 million entries: the first screen by extension took 57 ms by
/// comparing and 134 to 160 ms by numbering; the last rows 0.6 to 1.0 s by
/// comparing and 0.15 to 0.2 s by numbering.
const FEW_ROWS: usize = 1_000;

/// Parent of entries directly under the volume root.
pub(crate) const TOP: u32 = u32::MAX;

pub(crate) const DIR: u8 = 1;
pub(crate) const HIDDEN: u8 = 2;
pub(crate) const SYSTEM: u8 = 4;
pub(crate) const DEAD: u8 = 8;
/// The name uses only plain English letters, digits and signs, so its
/// lower-case form is made while searching instead of being stored.
pub(crate) const ASCII: u8 = 16;

/// Longest chain of folders followed when building a path. A Windows path
/// holds at most 32,767 characters (Microsoft Learn, "Maximum Path Length
/// Limitation"; Raymond Chen, The Old New Thing, 2025-06-11)
/// and each level at least two ("a\"), so no path Windows
/// programs can open is deeper. A deeper chain may still come about by
/// moving one deep folder under another, as a move checks only the path
/// given. Unit tests use a short limit, so their
/// chains past it stay small.
pub(crate) const MAX_DEPTH: usize = if cfg!(test) { 256 } else { 16_384 };

/// One file or folder: 43 bytes, packed without gaps.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry {
    pub key: u64,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub name: u32,
    pub parent: u32,
    pub name_len: u16,
    pub flags: u8,
}

impl Entry {
    pub(crate) fn is_dead(&self) -> bool {
        self.flags & DEAD != 0
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.flags & DIR != 0
    }

    fn is_ascii(&self) -> bool {
        self.flags & ASCII != 0
    }
}

/// What a filter sees of an entry.
#[derive(Debug, Clone, Copy)]
pub struct EntryView<'a> {
    pub name: &'a str,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub is_dir: bool,
    pub hidden: bool,
    pub system: bool,
    parent: u32,
    below: &'a [Below],
}

impl EntryView<'_> {
    /// Whether the entry lies anywhere inside the search's folder number
    /// `i` (`SearchRequest::folders`), the folder itself not counted: the
    /// same as its full path, folded, starting with that folder's. `false`
    /// when no such folder was asked.
    pub fn below(&self, i: usize) -> bool {
        match self.below.get(i) {
            Some(Below::All) => true,
            Some(Below::Folders(bits)) => self.parent != TOP && bit(bits, self.parent),
            Some(Below::Nothing) | None => false,
        }
    }
}

/// Which entries of one volume lie inside one folder asked about.
#[derive(Debug, Clone)]
pub(crate) enum Below {
    /// The folder is the volume's root or above it.
    All,
    /// The folder is not on this volume or not in the index.
    Nothing,
    /// One bit per entry, set for the folder and every folder inside it:
    /// an entry lies inside when its parent's bit is set.
    Folders(Vec<u64>),
}

/// Entries changed by one batch, to be placed in the sorted lists.
#[derive(Debug, Default)]
pub(crate) struct Touched {
    pub ids: Vec<u32>,
    /// New folders. They slot into the folder order without moving others.
    pub folders_added: Vec<u32>,
    pub folders_removed: bool,
    /// Folders renamed, moved, or turned from file to folder (or back): each
    /// one's whole subtree changes place in the path order.
    pub moved: Vec<u32>,
}

pub(crate) struct Lists {
    pub lists: [Vec<u32>; 4],
    /// New folder order and ranks, when folders were added, removed or
    /// moved.
    pub folder_order: Option<(Vec<u32>, HashMap<u32, u32>)>,
}

/// Above this many folders to place in one batch (new ones and those inside
/// a moved folder), the folder order is sorted again from scratch instead of
/// slotting each one in.
const FOLDER_INSERT_LIMIT: usize = 20_000;

fn bit(bits: &[u64], id: u32) -> bool {
    bits[(id >> 6) as usize] >> (id & 63) & 1 == 1
}

/// Sets the bit; `true` if it was not set before.
fn set_bit(bits: &mut [u64], id: u32) -> bool {
    let word = &mut bits[(id >> 6) as usize];
    let was = *word >> (id & 63) & 1 == 1;
    *word |= 1 << (id & 63);
    !was
}

/// Per-thread scratch space while matching.
#[derive(Default)]
pub(crate) struct Scratch {
    pub buf: Vec<u8>,
    /// The last folder whose path was built, and that path.
    pub folder: Option<(u32, String)>,
    pub full: String,
}

/// Where a name was stored.
pub(crate) struct StoredName {
    pub at: u32,
    pub len: u16,
    /// Stored lower-case form, for names with other than English letters
    /// whose lower-case form differs.
    pub fold: Option<(u32, u16)>,
    /// [`ASCII`] or 0.
    pub ascii: u8,
}

fn lower(b: &u8) -> u8 {
    b.to_ascii_lowercase()
}

fn cmp_ci(a: &[u8], b: &[u8]) -> Ordering {
    a.iter().map(lower).cmp(b.iter().map(lower))
}

#[derive(Debug, Clone)]
pub(crate) struct VolumeData {
    pub info: VolumeInfo,
    pub entries: ChunkVec<Entry>,
    pub names: Arena,
    /// Entry -> lower-case form of its name, only for names with other than
    /// English letters whose lower-case form differs.
    pub folds: HashMap<u32, (u32, u16)>,
    pub keys: KeyTable,
    /// Parent key -> entries waiting for that folder to arrive.
    pub orphans: HashMap<u64, Vec<u32>>,
    /// Entry -> the parent key it is waiting for.
    pub waiting: HashMap<u32, u64>,
    /// Entry ids in order, one list per kept [`SortKey`]. Only live entries.
    pub lists: [Vec<u32>; 4],
    /// Live folders sorted by path.
    pub folder_order: Vec<u32>,
    /// Folder -> its position in `folder_order`, from 1. Entries directly
    /// under the root have rank 0.
    pub ranks: HashMap<u32, u32>,
    pub dead: usize,
    /// A batch's entries are changed but its sorted lists not yet switched
    /// in: changed entries may show in their old places for that moment.
    pub settling: bool,
    /// The folder order is known to be sorted: always, except after a load
    /// until `Index::check_orders` has looked.
    pub order_checked: bool,
    /// Where the indexer stopped, so it can resume (NTFS: change journal
    /// position). Opaque to the index.
    pub cursor: Vec<u8>,
    pub state: VolumeState,
    /// Live entries ordered by folder, then lower-case name: finds an entry
    /// by its folder and name. Only for volumes whose indexer asks for it.
    pub lookup: Option<Vec<u32>>,
}

impl VolumeData {
    pub(crate) fn new(info: VolumeInfo) -> Self {
        Self {
            state: VolumeState::Online,
            lookup: None,
            info,
            entries: ChunkVec::default(),
            names: Arena::default(),
            folds: HashMap::new(),
            keys: KeyTable::default(),
            orphans: HashMap::new(),
            waiting: HashMap::new(),
            lists: Default::default(),
            folder_order: Vec::new(),
            ranks: HashMap::new(),
            dead: 0,
            settling: false,
            order_checked: true,
            cursor: Vec::new(),
        }
    }

    pub(crate) fn alive(&self) -> usize {
        self.entries.len() - self.dead
    }

    pub(crate) fn entry(&self, id: u32) -> &Entry {
        self.entries.get(id)
    }

    pub(crate) fn name_bytes(&self, id: u32) -> &[u8] {
        let e = self.entry(id);
        self.names.get(e.name, e.name_len)
    }

    pub(crate) fn name(&self, id: u32) -> &str {
        std::str::from_utf8(self.name_bytes(id)).expect("names are stored from str")
    }

    /// The stored lower-case form of a name with other than English
    /// letters; `None` for plain English names, which are lower-cased on
    /// the fly.
    pub(crate) fn fold_slice(&self, id: u32) -> Option<&[u8]> {
        if self.entry(id).is_ascii() {
            return None;
        }
        Some(match self.folds.get(&id) {
            Some(&(at, len)) => self.names.get(at, len),
            None => self.name_bytes(id),
        })
    }

    fn push_fold(&self, id: u32, out: &mut Vec<u8>) {
        match self.fold_slice(id) {
            Some(f) => out.extend_from_slice(f),
            None => out.extend(self.name_bytes(id).iter().map(lower)),
        }
    }

    /// Compares lower-case forms of two names without building them.
    fn cmp_fold(&self, a: u32, b: u32) -> Ordering {
        self.cmp_fold_with(a, self, b)
    }

    /// [`Self::cmp_fold`] against an entry of another volume.
    pub(crate) fn cmp_fold_with(&self, a: u32, other: &VolumeData, b: u32) -> Ordering {
        match (self.fold_slice(a), other.fold_slice(b)) {
            (Some(x), Some(y)) => x.cmp(y),
            (None, Some(y)) => self.name_bytes(a).iter().map(lower).cmp(y.iter().copied()),
            (Some(x), None) => x.iter().copied().cmp(other.name_bytes(b).iter().map(lower)),
            (None, None) => cmp_ci(self.name_bytes(a), other.name_bytes(b)),
        }
    }

    fn extension(&self, id: u32) -> &str {
        if self.entry(id).is_dir() {
            return "";
        }
        self.name(id).rsplit_once('.').map_or("", |(_, ext)| ext)
    }

    fn cmp_extension(&self, a: u32, b: u32) -> Ordering {
        self.cmp_extension_with(a, self, b)
    }

    /// Compares lower-case extensions, against an entry of any volume.
    pub(crate) fn cmp_extension_with(&self, a: u32, other: &VolumeData, b: u32) -> Ordering {
        let (x, y) = (self.extension(a), other.extension(b));
        if x.is_ascii() && y.is_ascii() {
            cmp_ci(x.as_bytes(), y.as_bytes())
        } else {
            fold::fold(x).cmp(&fold::fold(y))
        }
    }

    pub(crate) fn attribute_bits(&self, id: u32) -> u8 {
        self.entry(id).flags & (DIR | HIDDEN | SYSTEM)
    }

    pub(crate) fn view(&self, id: u32) -> EntryView<'_> {
        self.view_below(id, &[])
    }

    /// [`view`](Self::view), answering [`EntryView::below`] from `below`.
    pub(crate) fn view_below<'a>(&'a self, id: u32, below: &'a [Below]) -> EntryView<'a> {
        let e = *self.entry(id);
        EntryView {
            name: self.name(id),
            size: e.size,
            modified: e.modified,
            created: e.created,
            is_dir: e.is_dir(),
            hidden: e.flags & HIDDEN != 0,
            system: e.flags & SYSTEM != 0,
            parent: e.parent,
            below,
        }
    }

    /// [`Self::below`] without the folder order: the folders whose own
    /// names, from the top down, are `key`'s parts (joined by zero bytes)
    /// are marked, then each live folder takes its parent's mark, each
    /// folder looked at once.
    fn below_by_parents(&self, key: &[u8]) -> Below {
        let parts: Vec<&[u8]> = key.split(|&b| b == 0).collect();
        let last = parts[parts.len() - 1];
        let mut name = Vec::new();
        let folded = |id: u32, name: &mut Vec<u8>| {
            name.clear();
            self.push_fold(id, name);
        };
        // 0: not known yet, 1: inside (or the folder itself), 2: outside.
        let mut state = vec![0u8; self.entries.len()];
        let folders = self.live_ids_where(|e| e.is_dir());
        for &f in &folders {
            folded(f, &mut name);
            if name != last {
                continue;
            }
            let mut cur = f;
            let mut whole = true;
            for part in parts.iter().rev() {
                if cur == TOP {
                    whole = false;
                    break;
                }
                folded(cur, &mut name);
                if name != *part {
                    whole = false;
                    break;
                }
                cur = self.entry(cur).parent;
            }
            if whole && cur == TOP {
                state[f as usize] = 1;
            }
        }
        let mut chain = Vec::new();
        let mut any = false;
        for &f in &folders {
            chain.clear();
            let mut cur = f;
            let mark = loop {
                if cur == TOP || chain.len() > MAX_DEPTH {
                    break 2;
                }
                match state[cur as usize] {
                    0 => {
                        chain.push(cur);
                        cur = self.entry(cur).parent;
                    }
                    s => break s,
                }
            };
            for &c in &chain {
                state[c as usize] = mark;
            }
            any |= mark == 1;
        }
        if !any {
            return Below::Nothing;
        }
        let mut bits = vec![0u64; self.entries.len().div_ceil(64)];
        for &f in &folders {
            if state[f as usize] == 1 {
                set_bit(&mut bits, f);
            }
        }
        Below::Folders(bits)
    }

    /// Which entries lie inside the folder `prefix` names: its full path,
    /// folded, followed by the volume's separator. The folders inside a
    /// folder follow it in the folder order (names are joined by a zero
    /// byte, which sorts before any letter), so they are found by two
    /// binary searches, without building any entry's path. While a batch
    /// is being placed, or after a load until the orders are checked, the
    /// folder order may be wrong: then the folder is found by its names and
    /// the folders inside it through their parents ([`Self::below_by_parents`]).
    pub(crate) fn below(&self, prefix: &[u8]) -> Below {
        let mut sep = [0u8; 4];
        let sep: &[u8] = self.info.separator.encode_utf8(&mut sep).as_bytes();
        let path = prefix.strip_suffix(sep).unwrap_or(prefix);
        let root = fold::fold(self.info.root.trim_end_matches(self.info.separator));
        // The volume's root, or a folder above it: all of the volume.
        if root
            .strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(sep))
        {
            return Below::All;
        }
        let Some(rest) = path
            .strip_prefix(root.as_slice())
            .and_then(|rest| rest.strip_prefix(sep))
        else {
            return Below::Nothing;
        };
        // The folder's names joined by zero bytes, as the folder order
        // sorts them. Separators are one byte (`\` or `/`).
        let key: Vec<u8> = rest
            .iter()
            .map(|&b| if b == sep[0] { 0 } else { b })
            .collect();
        if self.settling || !self.order_checked || self.folder_order.len() != self.ranks.len() {
            return self.below_by_parents(&key);
        }
        let inside = |p: &[u8]| p.starts_with(&key) && (p.len() == key.len() || p[key.len()] == 0);
        let mut bits = vec![0u64; self.entries.len().div_ceil(64)];
        let lo = self
            .folder_order
            .partition_point(|&f| self.folded_folder_path(f) < key);
        let hi =
            lo + self.folder_order[lo..].partition_point(|&f| inside(&self.folded_folder_path(f)));
        if lo == hi {
            return Below::Nothing;
        }
        for &f in &self.folder_order[lo..hi] {
            set_bit(&mut bits, f);
        }
        Below::Folders(bits)
    }

    /// Folders from the top down to `folder`, without the root.
    fn chain(&self, folder: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = folder;
        while cur != TOP && chain.len() < MAX_DEPTH {
            chain.push(cur);
            cur = self.entry(cur).parent;
        }
        chain.reverse();
        chain
    }

    /// Full path of a folder, as shown to the user. `TOP` is the root.
    pub(crate) fn folder_path(&self, folder: u32) -> String {
        let mut out = self.info.root.clone();
        for (i, id) in self.chain(folder).into_iter().enumerate() {
            if i > 0 || !out.ends_with(self.info.separator) {
                out.push(self.info.separator);
            }
            out.push_str(self.name(id));
        }
        out
    }

    /// A folder's path folded, components joined by zero bytes, so a folder
    /// sorts right before its own contents.
    pub(crate) fn folded_folder_path(&self, folder: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, id) in self.chain(folder).into_iter().enumerate() {
            if i > 0 {
                out.push(0);
            }
            self.push_fold(id, &mut out);
        }
        out
    }

    pub(crate) fn store_name(&mut self, name: &str) -> StoredName {
        let len = name.len() as u16;
        let at = self.names.push(name.as_bytes());
        if name.is_ascii() {
            return StoredName {
                at,
                len,
                fold: None,
                ascii: ASCII,
            };
        }
        let folded = fold::fold(name);
        let fold =
            (folded != name.as_bytes()).then(|| (self.names.push(&folded), folded.len() as u16));
        StoredName {
            at,
            len,
            fold,
            ascii: 0,
        }
    }

    /// Records where an entry's lower-case name is, replacing any earlier.
    pub(crate) fn set_fold(&mut self, id: u32, fold: Option<(u32, u16)>) {
        match fold {
            Some(f) => {
                self.folds.insert(id, f);
            }
            None => {
                self.folds.remove(&id);
            }
        }
    }

    fn acceptable(&self, e: &NewEntry) -> bool {
        !e.name.is_empty()
            && e.name.len() <= MAX_NAME_BYTES
            && !e.name.contains(self.info.separator)
            && !e.name.contains('\0')
            && e.key != self.info.root_key
            && e.parent != e.key
            && self.names.has_room()
    }

    /// Whether following parents up from `from` reaches `target`, or runs
    /// longer than any real folder chain.
    fn reaches(&self, from: u32, target: u32) -> bool {
        let mut cur = from;
        for _ in 0..MAX_DEPTH {
            if cur == TOP {
                return false;
            }
            if cur == target {
                return true;
            }
            cur = self.entry(cur).parent;
        }
        true
    }

    /// Marks `id` as waiting for the folder with `key`, shown under the
    /// root until that folder arrives.
    fn wait_for(&mut self, id: u32, key: u64) {
        if self.waiting.insert(id, key) != Some(key) {
            self.orphans.entry(key).or_default().push(id);
        }
    }

    /// Applies a batch to the entries. The sorted lists are not touched; see
    /// [`Self::build_lists`] and [`Self::install`].
    pub(crate) fn apply_changes(&mut self, changes: Vec<Change>) -> (ApplyReport, Touched) {
        let mut report = ApplyReport::default();
        let mut touched = Touched::default();
        let mut parents: Vec<(u32, u64)> = Vec::new();
        // Folders removed in this batch.
        let mut lost: Vec<u32> = Vec::new();

        let mut changes = changes.into_iter().peekable();
        while let Some(change) = changes.next() {
            match change {
                Change::Upsert(e) => {
                    if !self.acceptable(&e) {
                        report.rejected += 1;
                        continue;
                    }
                    let flags = (if e.is_dir { DIR } else { 0 })
                        | (if e.hidden { HIDDEN } else { 0 })
                        | (if e.system { SYSTEM } else { 0 });
                    if let Some(id) = self.keys.get(e.key) {
                        let old = *self.entry(id);
                        let renamed = self.name(id) != e.name;
                        let mut new = old;
                        new.flags = flags | (old.flags & ASCII);
                        if renamed {
                            let s = self.store_name(&e.name);
                            (new.name, new.name_len) = (s.at, s.len);
                            new.flags = flags | s.ascii;
                            self.set_fold(id, s.fold);
                        }
                        new.size = e.size;
                        new.modified = e.modified;
                        new.created = e.created;
                        // A change of case only keeps the folder's place in
                        // the folder order: it sorts by lower-case paths.
                        let same_place = !renamed
                            || (old.is_dir() && fold::fold(&e.name) == fold::fold(self.name(id)));
                        if (old.is_dir() || e.is_dir) && (!same_place || old.is_dir() != e.is_dir) {
                            touched.moved.push(id);
                        }
                        *self.entries.get_mut(id) = new;
                        if old.is_dir() && !e.is_dir {
                            // A folder that became a file lets go of what is
                            // inside, as if it had been removed.
                            lost.push(id);
                        } else if !old.is_dir() && e.is_dir {
                            self.adopt_waiting_children(e.key, id, &mut touched);
                        }
                        report.changed += 1;
                        touched.ids.push(id);
                        parents.push((id, e.parent));
                    } else {
                        let s = self.store_name(&e.name);
                        let id = self.entries.push(Entry {
                            key: e.key,
                            size: e.size,
                            modified: e.modified,
                            created: e.created,
                            name: s.at,
                            parent: TOP,
                            name_len: s.len,
                            flags: flags | s.ascii,
                        });
                        self.set_fold(id, s.fold);
                        self.keys.insert(e.key, id);
                        if e.is_dir {
                            touched.folders_added.push(id);
                        }
                        report.added += 1;
                        touched.ids.push(id);
                        parents.push((id, e.parent));
                        if e.is_dir {
                            self.adopt_waiting_children(e.key, id, &mut touched);
                        }
                    }
                }
                Change::Remove { key } => {
                    if let Some(id) = self.keys.get(key) {
                        self.remove_id(id, &mut report, &mut touched, &mut lost);
                    }
                }
                Change::RemoveTree { key } => {
                    // Trees removed one after another (a deleted folder is
                    // reported folder by folder) are found in one pass.
                    let mut keys = vec![key];
                    while let Some(Change::RemoveTree { key }) = changes.peek() {
                        keys.push(*key);
                        changes.next();
                    }
                    // What is inside is decided by the parent links,
                    // including those made earlier in this batch.
                    self.link_parents(&mut parents, &mut touched);
                    let tops: HashSet<u32> =
                        keys.iter().filter_map(|&k| self.keys.get(k)).collect();
                    let mut folders = vec![0u64; self.entries.len().div_ceil(64)];
                    let mut any_folder = false;
                    for &id in &tops {
                        if self.entry(id).is_dir() {
                            set_bit(&mut folders, id);
                            any_folder = true;
                        }
                    }
                    let mut ids: Vec<u32> = tops.iter().copied().collect();
                    if any_folder {
                        let inside: Vec<u32> = self
                            .live_ids()
                            .into_par_iter()
                            .filter(|id| !tops.contains(id) && self.inside_any(*id, &folders))
                            .collect();
                        ids.extend(inside);
                    }
                    for id in ids {
                        self.remove_id(id, &mut report, &mut touched, &mut lost);
                    }
                }
            }
        }

        self.link_parents(&mut parents, &mut touched);
        if !lost.is_empty() {
            self.rehome_children(&lost, &mut touched);
        }
        if !touched.moved.is_empty() {
            self.retry_waiting(&mut touched);
        }
        if !touched.ids.is_empty() {
            self.settling = true;
        }
        (report, touched)
    }

    /// Sets the parent links queued in this batch so far, and empties the
    /// queue.
    fn link_parents(&mut self, parents: &mut Vec<(u32, u64)>, touched: &mut Touched) {
        if parents.is_empty() {
            return;
        }
        let added: HashSet<u32> = touched.folders_added.iter().copied().collect();
        for (id, parent_key) in parents.drain(..) {
            if self.entry(id).is_dead() {
                continue;
            }
            let parent = if parent_key == self.info.root_key {
                self.waiting.remove(&id);
                TOP
            } else if let Some(p) = self.keys.get(parent_key)
                && self.entry(p).is_dir()
                && !self.reaches(p, id)
            {
                self.waiting.remove(&id);
                p
            } else {
                // The folder has not arrived yet, is a file, or would hold
                // itself:
                // shown under the root until the folder arrives.
                self.wait_for(id, parent_key);
                TOP
            };
            let e = self.entries.get_mut(id);
            if e.parent != parent {
                e.parent = parent;
                if e.is_dir() && !added.contains(&id) {
                    touched.moved.push(id);
                }
            }
        }
    }

    fn remove_id(
        &mut self,
        id: u32,
        report: &mut ApplyReport,
        touched: &mut Touched,
        lost: &mut Vec<u32>,
    ) {
        let key = self.entry(id).key;
        self.keys.remove(key);
        let e = self.entries.get_mut(id);
        e.flags |= DEAD;
        let was_dir = e.is_dir();
        self.folds.remove(&id);
        if was_dir {
            touched.folders_removed = true;
            lost.push(id);
        }
        self.waiting.remove(&id);
        self.dead += 1;
        report.removed += 1;
        touched.ids.push(id);
    }

    /// Orders the folder-and-name lookup.
    fn lookup_cmp(&self, a: u32, b: u32) -> Ordering {
        { self.entry(a).parent }
            .cmp(&{ self.entry(b).parent })
            .then_with(|| self.cmp_fold(a, b))
            .then_with(|| self.name_bytes(a).cmp(self.name_bytes(b)))
            .then(a.cmp(&b))
    }

    /// The lookup built from scratch.
    pub(crate) fn full_lookup(&self) -> Vec<u32> {
        let mut ids = self.live_ids();
        ids.par_sort_unstable_by(|&a, &b| self.lookup_cmp(a, b));
        ids
    }

    /// The lookup after a batch that changed `ids`: the others keep their
    /// order, the changed ones are placed again.
    pub(crate) fn updated_lookup(&self, ids: &[u32]) -> Vec<u32> {
        let Some(old) = &self.lookup else {
            return self.full_lookup();
        };
        let changed: HashSet<u32> = ids.iter().copied().collect();
        let keep: Vec<u32> = old
            .par_iter()
            .copied()
            .filter(|id| !changed.contains(id) && !self.entry(*id).is_dead())
            .collect();
        let mut add: Vec<u32> = changed
            .into_iter()
            .filter(|&id| !self.entry(id).is_dead())
            .collect();
        add.sort_unstable_by(|&a, &b| self.lookup_cmp(a, b));
        let mut out = Vec::with_capacity(keep.len() + add.len());
        let mut add = add.into_iter().peekable();
        for id in keep {
            while let Some(&a) = add.peek() {
                if self.lookup_cmp(a, id) != Ordering::Less {
                    break;
                }
                out.push(a);
                add.next();
            }
            out.push(id);
        }
        out.extend(add);
        out
    }

    /// Compares an entry's lower-case name with a lower-case name.
    fn cmp_fold_to(&self, id: u32, folded: &[u8]) -> Ordering {
        match self.fold_slice(id) {
            Some(f) => f.cmp(folded),
            None => self
                .name_bytes(id)
                .iter()
                .map(lower)
                .cmp(folded.iter().copied()),
        }
    }

    /// The key of the entry called `name` in the folder with `parent_key`,
    /// upper and lower case aside. An entry whose name matches exactly is
    /// preferred. `None` without a lookup.
    pub(crate) fn find_child(&self, parent_key: u64, name: &str) -> Option<u64> {
        let lookup = self.lookup.as_ref()?;
        let parent = if parent_key == self.info.root_key {
            TOP
        } else {
            let p = self.keys.get(parent_key)?;
            if !self.entry(p).is_dir() {
                return None;
            }
            p
        };
        let folded = fold::fold(name);
        let at = lookup.partition_point(|&id| {
            { self.entry(id).parent }
                .cmp(&parent)
                .then_with(|| self.cmp_fold_to(id, &folded))
                == Ordering::Less
        });
        let mut first = None;
        for &id in &lookup[at..] {
            if { self.entry(id).parent } != parent
                || self.cmp_fold_to(id, &folded) != Ordering::Equal
            {
                break;
            }
            // Entries waiting for their folder sit at the top for now; they
            // are not really there.
            if parent == TOP && self.waiting.contains_key(&id) {
                continue;
            }
            if self.name_bytes(id) == name.as_bytes() {
                return Some(self.entry(id).key);
            }
            // The same letters in the other form are another file.
            if first.is_none() && fold::same_but_case(self.name(id), name) {
                first = Some(self.entry(id).key);
            }
        }
        first
    }

    /// See [`crate::Index::ends_empty`].
    pub(crate) fn ends_empty(&self, names: &[&str]) -> bool {
        let mut at = TOP;
        for step in 0..=names.len() {
            let name = names.get(step).map(|n| (*n, fold::fold(n)));
            let (mut holds, mut like, mut same) = (false, None, None);
            for id in self.live_ids() {
                if { self.entry(id).parent } != at || at == TOP && self.waiting.contains_key(&id) {
                    continue;
                }
                holds = true;
                let Some((name, folded)) = &name else { break };
                if self.cmp_fold_to(id, folded) == Ordering::Equal
                    && fold::same_but_case(self.name(id), name)
                {
                    like = Some(id);
                    if self.name_bytes(id) == name.as_bytes() {
                        same = Some(id);
                        break;
                    }
                }
            }
            if !holds {
                return true;
            }
            match same.or(like) {
                Some(id) => at = id,
                None => return false,
            }
        }
        false
    }

    /// The highest key in use, if any.
    pub(crate) fn max_key(&self) -> Option<u64> {
        self.live_ids()
            .into_par_iter()
            .map(|id| self.entry(id).key)
            .max()
    }

    /// Live entries still inside a removed folder go back to waiting for
    /// that folder's key, or to the folder now holding the key if it was
    /// added again in the same batch.
    fn rehome_children(&mut self, lost: &[u32], touched: &mut Touched) {
        let lost: HashSet<u32> = lost.iter().copied().collect();
        let children: Vec<u32> = self
            .live_ids()
            .into_par_iter()
            .filter(|&id| lost.contains(&{ self.entry(id).parent }))
            .collect();
        for child in children {
            let key = self.entry(self.entry(child).parent).key;
            let parent = match self.keys.get(key) {
                Some(p) if self.entry(p).is_dir() && !self.reaches(p, child) => {
                    self.waiting.remove(&child);
                    p
                }
                _ => {
                    self.wait_for(child, key);
                    TOP
                }
            };
            let e = self.entries.get_mut(child);
            e.parent = parent;
            if e.is_dir() {
                touched.moved.push(child);
            }
            touched.ids.push(child);
        }
    }

    /// Entries waiting for a folder that exists were refused because they
    /// would have been nested too deep, or inside themselves. After folders
    /// moved, that may no longer be so: each is tried again.
    fn retry_waiting(&mut self, touched: &mut Touched) {
        let mut ready: Vec<(u32, u32, u64)> = self
            .waiting
            .iter()
            .filter_map(|(&child, &key)| {
                let p = self.keys.get(key)?;
                self.entry(p).is_dir().then_some((child, p, key))
            })
            .collect();
        // In a fixed order, so two entries waiting for each other always
        // settle the same way.
        ready.sort_unstable();
        for (child, p, key) in ready {
            if self.reaches(p, child) {
                continue;
            }
            // Its own contents must fit below it too.
            if self.entry(child).is_dir()
                && self.depth_of(p) + 1 + self.levels_below(child) > MAX_DEPTH
            {
                continue;
            }
            self.waiting.remove(&child);
            if let Some(list) = self.orphans.get_mut(&key) {
                list.retain(|&c| c != child);
                if list.is_empty() {
                    self.orphans.remove(&key);
                }
            }
            let e = self.entries.get_mut(child);
            e.parent = p;
            if e.is_dir() {
                touched.moved.push(child);
            }
            touched.ids.push(child);
        }
    }

    /// How many folders hold `folder`, counting itself.
    fn depth_of(&self, folder: u32) -> usize {
        let mut depth = 0;
        let mut cur = folder;
        while cur != TOP && depth <= MAX_DEPTH {
            depth += 1;
            cur = self.entry(cur).parent;
        }
        depth
    }

    /// How many levels the deepest entry inside `folder` sits below it; 0
    /// when it is empty. One pass over every entry, so only used for the
    /// rare folder waiting to return.
    fn levels_below(&self, folder: u32) -> usize {
        self.live_ids()
            .into_par_iter()
            .map(|id| {
                let mut cur = self.entry(id).parent;
                let mut levels = 1;
                while cur != TOP && levels <= MAX_DEPTH {
                    if cur == folder {
                        return levels;
                    }
                    levels += 1;
                    cur = self.entry(cur).parent;
                }
                0
            })
            .max()
            .unwrap_or(0)
    }

    fn adopt_waiting_children(&mut self, key: u64, id: u32, touched: &mut Touched) {
        let Some(children) = self.orphans.remove(&key) else {
            return;
        };
        for child in children {
            if self.waiting.get(&child) == Some(&key) {
                self.waiting.remove(&child);
                let e = self.entries.get_mut(child);
                e.parent = id;
                if e.is_dir() {
                    touched.moved.push(child);
                }
                touched.ids.push(child);
            }
        }
    }

    pub(crate) fn rank_of(&self, parent: u32) -> u32 {
        Self::rank(&self.ranks, parent)
    }

    fn rank(ranks: &HashMap<u32, u32>, parent: u32) -> u32 {
        if parent == TOP {
            0
        } else {
            ranks.get(&parent).copied().unwrap_or(u32::MAX)
        }
    }

    pub(crate) fn compare(
        &self,
        key: SortKey,
        ranks: &HashMap<u32, u32>,
        a: u32,
        b: u32,
    ) -> Ordering {
        let (ea, eb) = (*self.entry(a), *self.entry(b));
        let primary = match key {
            SortKey::Name => Ordering::Equal,
            SortKey::Path => Self::rank(ranks, ea.parent).cmp(&Self::rank(ranks, eb.parent)),
            SortKey::Size => { ea.size }.cmp(&{ eb.size }),
            SortKey::Modified => { ea.modified }.cmp(&{ eb.modified }),
            SortKey::Created => { ea.created }.cmp(&{ eb.created }),
            SortKey::Extension => self.cmp_extension(a, b),
            SortKey::Attributes => self.attribute_bits(a).cmp(&self.attribute_bits(b)),
        };
        primary
            .then_with(|| self.cmp_fold(a, b))
            .then_with(|| self.name_bytes(a).cmp(self.name_bytes(b)))
            .then(a.cmp(&b))
    }

    fn live_ids(&self) -> Vec<u32> {
        self.live_ids_where(|_| true)
    }

    fn live_ids_where(&self, test: impl Fn(&Entry) -> bool + Sync) -> Vec<u32> {
        self.entries
            .chunks()
            .par_iter()
            .enumerate()
            .flat_map_iter(|(c, chunk)| {
                let base = (c * CHUNK) as u32;
                let test = &test;
                chunk
                    .iter()
                    .enumerate()
                    .filter(move |(_, e)| !e.is_dead() && test(e))
                    .map(move |(i, _)| base + i as u32)
            })
            .collect()
    }

    /// Whether any folder above `id` has its bit set.
    fn inside_any(&self, id: u32, bits: &[u64]) -> bool {
        let mut cur = self.entry(id).parent;
        for _ in 0..MAX_DEPTH {
            if cur == TOP {
                return false;
            }
            if bit(bits, cur) {
                return true;
            }
            cur = self.entry(cur).parent;
        }
        false
    }

    /// Every live folder, sorted by path.
    pub(crate) fn full_folder_order(&self) -> Vec<u32> {
        let mut folders: Vec<(Vec<u8>, u32)> = self
            .live_ids()
            .into_par_iter()
            .filter(|&id| self.entry(id).is_dir())
            .map(|id| (self.folded_folder_path(id), id))
            .collect();
        folders.par_sort_unstable();
        folders.into_iter().map(|(_, id)| id).collect()
    }

    /// The folder order after a batch, without sorting every folder again.
    ///
    /// New folders, moved folders and every folder inside a moved one are
    /// taken out and slotted back in by binary search on their new paths.
    /// No other folder's path changed, so the rest stay in order. Also
    /// returns one bit per entry, set for the folders slotted in. `None` when
    /// so many folders need placing that sorting all of them is cheaper.
    fn reordered_folders(&self, touched: &Touched) -> Option<(Vec<u32>, Vec<u64>)> {
        let live_dir = |id: u32| !self.entry(id).is_dead() && self.entry(id).is_dir();
        let mut bits = vec![0u64; self.entries.len().div_ceil(64)];
        let mut place = Vec::new();
        for &id in touched.moved.iter().chain(&touched.folders_added) {
            if live_dir(id) && set_bit(&mut bits, id) {
                place.push(id);
            }
        }
        if !touched.moved.is_empty() {
            let top = bits.clone();
            let inside: Vec<u32> = self
                .folder_order
                .par_iter()
                .copied()
                .filter(|&f| live_dir(f) && !bit(&top, f) && self.inside_any(f, &top))
                .collect();
            for f in inside {
                if set_bit(&mut bits, f) {
                    place.push(f);
                }
            }
        }
        if place.len() > FOLDER_INSERT_LIMIT {
            return None;
        }
        let order: Vec<u32> = self
            .folder_order
            .par_iter()
            .copied()
            .filter(|&id| live_dir(id) && !bit(&bits, id))
            .collect();
        let mut added: Vec<(Vec<u8>, u32)> = place
            .into_par_iter()
            .map(|id| (self.folded_folder_path(id), id))
            .collect();
        added.sort_unstable();
        let places: Vec<usize> = added
            .par_iter()
            .map(|(path, id)| {
                order.partition_point(|&f| {
                    let p = self.folded_folder_path(f);
                    (&p, f) < (path, *id)
                })
            })
            .collect();
        let mut out = Vec::with_capacity(order.len() + added.len());
        let mut from = 0;
        for ((_, id), at) in added.into_iter().zip(places) {
            out.extend_from_slice(&order[from..at]);
            out.push(id);
            from = at;
        }
        out.extend_from_slice(&order[from..]);
        Some((out, bits))
    }

    pub(crate) fn ranks_from(order: &[u32]) -> HashMap<u32, u32> {
        order
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i as u32 + 1))
            .collect()
    }

    pub(crate) fn full_sort(&self, key: SortKey, ranks: &HashMap<u32, u32>) -> Vec<u32> {
        let mut ids = self.live_ids();
        ids.par_sort_unstable_by(|&a, &b| self.compare(key, ranks, a, b));
        ids
    }

    /// `old` without touched or removed entries, with `fresh` placed by
    /// binary search, so comparisons grow with the batch, not the volume.
    fn merge(
        &self,
        key: SortKey,
        ranks: &HashMap<u32, u32>,
        old: &[u32],
        touched_bits: &[u64],
        fresh: &[u32],
    ) -> Vec<u32> {
        let is_touched = |id: u32| touched_bits[(id >> 6) as usize] >> (id & 63) & 1 == 1;
        let kept: Vec<u32> = old
            .par_iter()
            .copied()
            .filter(|&id| !is_touched(id) && !self.entry(id).is_dead())
            .collect();
        let mut fresh: Vec<u32> = fresh.to_vec();
        fresh.par_sort_unstable_by(|&a, &b| self.compare(key, ranks, a, b));
        let places: Vec<usize> = fresh
            .par_iter()
            .map(|&f| kept.partition_point(|&k| self.compare(key, ranks, k, f) == Ordering::Less))
            .collect();
        let mut out = Vec::with_capacity(kept.len() + fresh.len());
        let mut from = 0;
        for (id, at) in fresh.into_iter().zip(places) {
            out.extend_from_slice(&kept[from..at]);
            out.push(id);
            from = at;
        }
        out.extend_from_slice(&kept[from..]);
        out
    }

    /// New sorted lists with `touched` placed. Runs while searches go on.
    ///
    /// When a folder was renamed or moved, everything inside it is placed
    /// again in the path order too; the rest keep their order.
    pub(crate) fn build_lists(&self, touched: &Touched, force_full: bool) -> Lists {
        let full = force_full || touched.ids.len() * 8 > self.alive().max(1);
        let mut path_full = full;
        // Folders slotted into the folder order, when some were moved.
        let mut placed: Option<Vec<u64>> = None;
        let folder_order = if full {
            Some(self.full_folder_order())
        } else if !touched.moved.is_empty()
            || !touched.folders_added.is_empty()
            || touched.folders_removed
        {
            match self.reordered_folders(touched) {
                Some((order, bits)) => {
                    if !touched.moved.is_empty() {
                        placed = Some(bits);
                    }
                    Some(order)
                }
                None => {
                    path_full = true;
                    Some(self.full_folder_order())
                }
            }
        } else {
            None
        };
        let folder_order = folder_order.map(|order| {
            let ranks = Self::ranks_from(&order);
            (order, ranks)
        });
        let ranks = folder_order.as_ref().map_or(&self.ranks, |(_, r)| r);

        let mut bits = vec![0u64; self.entries.len().div_ceil(64)];
        let mut fresh = Vec::new();
        for &id in &touched.ids {
            let word = &mut bits[(id >> 6) as usize];
            if *word >> (id & 63) & 1 == 0 {
                *word |= 1 << (id & 63);
                if !self.entry(id).is_dead() {
                    fresh.push(id);
                }
            }
        }

        // Entries directly inside a slotted-in folder change place in the
        // path order with it.
        let mut path_bits = Vec::new();
        let mut path_fresh = Vec::new();
        if let Some(placed) = &placed
            && !path_full
        {
            path_bits = bits.clone();
            path_fresh = fresh.clone();
            let inside = self.live_ids_where(|e| e.parent != TOP && bit(placed, e.parent));
            for id in inside {
                if set_bit(&mut path_bits, id) {
                    path_fresh.push(id);
                }
            }
            path_full = path_fresh.len() * 8 > self.alive().max(1);
        }

        let lists = SORT_KEYS.map(|key| {
            let old = &self.lists[key.kept()];
            if full || (key == SortKey::Path && path_full) {
                self.full_sort(key, ranks)
            } else if key == SortKey::Path && placed.is_some() {
                self.merge(key, ranks, old, &path_bits, &path_fresh)
            } else {
                self.merge(key, ranks, old, &bits, &fresh)
            }
        });
        Lists {
            lists,
            folder_order,
        }
    }

    pub(crate) fn install(&mut self, new: Lists) {
        self.lists = new.lists;
        if let Some((order, ranks)) = new.folder_order {
            self.folder_order = order;
            self.ranks = ranks;
        }
        self.settling = false;
    }

    /// Checks the folder order and every kept list against a fresh
    /// comparison. When any is out of order, returns how many, with lists
    /// to install in which those are sorted again. Runs while searches go
    /// on.
    pub(crate) fn checked_orders(&self) -> Option<(usize, Lists)> {
        let mut repaired = 0;
        let folders_ok = self
            .folder_order
            .par_windows(2)
            .all(|w| (self.folded_folder_path(w[0]), w[0]) < (self.folded_folder_path(w[1]), w[1]));
        let folder_order = (!folders_ok).then(|| {
            repaired += 1;
            let order = self.full_folder_order();
            let ranks = Self::ranks_from(&order);
            (order, ranks)
        });
        let ranks = folder_order.as_ref().map_or(&self.ranks, |(_, r)| r);
        let lists = SORT_KEYS.map(|key| {
            let list = &self.lists[key.kept()];
            let ok = (folders_ok || key != SortKey::Path)
                && list
                    .par_windows(2)
                    .all(|w| self.compare(key, ranks, w[0], w[1]) == Ordering::Less);
            if ok {
                list.clone()
            } else {
                repaired += 1;
                self.full_sort(key, ranks)
            }
        });
        (repaired > 0).then_some((
            repaired,
            Lists {
                lists,
                folder_order,
            },
        ))
    }

    /// An entry's full path, as shown to the user, built in `scratch`. The
    /// last folder's path is kept, since entries of one folder mostly sit
    /// next to each other.
    pub(crate) fn full_path<'s>(&self, id: u32, scratch: &'s mut Scratch) -> &'s str {
        let parent = self.entry(id).parent;
        if scratch.folder.as_ref().is_none_or(|(p, _)| *p != parent) {
            scratch.folder = Some((parent, self.folder_path(parent)));
        }
        let folder = &scratch.folder.as_ref().expect("just set").1;
        scratch.full.clear();
        scratch.full.push_str(folder);
        if !folder.ends_with(self.info.separator) {
            scratch.full.push(self.info.separator);
        }
        scratch.full.push_str(self.name(id));
        &scratch.full
    }

    /// One bit per entry: set when the entry is live and passes the test.
    /// The test gets scratch space of its own thread. Entries not looked at
    /// yet are left out once `stop` says so.
    pub(crate) fn match_bits(
        &self,
        test: &(dyn Fn(u32, &Entry, &mut Scratch) -> bool + Sync),
        stop: Option<&crate::StopTest>,
    ) -> Vec<u64> {
        let mut words = vec![0u64; self.entries.len().div_ceil(64)];
        words
            .par_chunks_mut(CHUNK / 64)
            .zip(self.entries.chunks().par_iter())
            .enumerate()
            .for_each_init(Scratch::default, |buf, (c, (words, chunk))| {
                if stop.is_some_and(|s| s()) {
                    return;
                }
                let base = (c * CHUNK) as u32;
                for (i, e) in chunk.iter().enumerate() {
                    if !e.is_dead() && test(base + i as u32, e, buf) {
                        words[i >> 6] |= 1 << (i & 63);
                    }
                }
            });
        words
    }

    /// Ids of matches at positions `start..end` in the order of `key`.
    pub(crate) fn window(
        &self,
        bits: &[u64],
        key: SortKey,
        descending: bool,
        start: usize,
        end: usize,
    ) -> Vec<u32> {
        match key.slot() {
            Some(slot) => Self::window_from_list(&self.lists[slot], bits, descending, start, end),
            None => self.window_by_sorting(bits, key, descending, start, end),
        }
    }

    fn window_from_list(
        list: &[u32],
        bits: &[u64],
        descending: bool,
        start: usize,
        end: usize,
    ) -> Vec<u32> {
        if start >= end {
            return Vec::new();
        }
        let set = |id: u32| {
            bits.get((id >> 6) as usize)
                .is_some_and(|w| w >> (id & 63) & 1 == 1)
        };
        let mut blocks: Vec<&[u32]> = list.chunks(CHUNK).collect();
        if descending {
            blocks.reverse();
        }
        let counts: Vec<usize> = blocks
            .par_iter()
            .map(|b| b.iter().filter(|&&id| set(id)).count())
            .collect();

        let mut out = Vec::with_capacity(end.saturating_sub(start).min(100_000));
        let mut seen = 0usize;
        for (block, count) in blocks.into_iter().zip(counts) {
            if seen + count <= start {
                seen += count;
                continue;
            }
            let ids: Box<dyn Iterator<Item = &u32>> = if descending {
                Box::new(block.iter().rev())
            } else {
                Box::new(block.iter())
            };
            for &id in ids {
                if !set(id) {
                    continue;
                }
                if seen >= start {
                    out.push(id);
                }
                seen += 1;
                if seen >= end {
                    return out;
                }
            }
        }
        out
    }

    /// For orders without a kept list (date created, extension,
    /// attributes). Entries that tie in these orders are ordered as in the
    /// name list, so each match gets a pair of numbers: its date, extension
    /// rank or attribute bits, then its place in the name list. Sorting
    /// those pairs gives exactly the order of [`Self::compare`], comparing
    /// numbers only. Each block of the name list keeps only its first `end`
    /// pairs, then those are narrowed to the rows asked for. Up to
    /// [`FEW_ROWS`] rows, comparing entries directly is quicker.
    fn window_by_sorting(
        &self,
        bits: &[u64],
        key: SortKey,
        descending: bool,
        start: usize,
        end: usize,
    ) -> Vec<u32> {
        if start >= end {
            return Vec::new();
        }
        // While a batch settles, the name list lacks its new entries and
        // ranks renamed ones by their old names; comparing stays exact.
        if end <= FEW_ROWS || self.settling {
            return self.window_by_comparing(bits, key, descending, start, end);
        }
        let list = &self.lists[SortKey::Name.kept()];
        let set = |id: u32| {
            bits.get((id >> 6) as usize)
                .is_some_and(|w| w >> (id & 63) & 1 == 1)
        };
        let ext_ranks = (key == SortKey::Extension).then(|| self.extension_ranks(list, &set));
        let primary = |id: u32, buf: &mut Vec<u8>| -> u64 {
            match key {
                // The sign bit flipped keeps the order of negative dates.
                SortKey::Created => ({ self.entry(id).created } as u64) ^ (1 << 63),
                SortKey::Attributes => u64::from(self.attribute_bits(id)),
                _ => {
                    self.folded_extension(id, buf);
                    let ranks = ext_ranks.as_ref().expect("ranks made for extension");
                    ranks[&buf[..]]
                }
            }
        };
        let cmp = |a: &(u64, u32), b: &(u64, u32)| if descending { b.cmp(a) } else { a.cmp(b) };
        let mut picked: Vec<(u64, u32)> = list
            .par_chunks(CHUNK)
            .enumerate()
            .map_init(Vec::new, |buf, (c, block)| {
                let base = (c * CHUNK) as u32;
                let mut pairs: Vec<(u64, u32)> = block
                    .iter()
                    .enumerate()
                    .filter(|&(_, &id)| set(id))
                    .map(|(i, &id)| (primary(id, buf), base + i as u32))
                    .collect();
                if pairs.len() > end {
                    pairs.select_nth_unstable_by(end - 1, cmp);
                    pairs.truncate(end);
                }
                pairs
            })
            .flatten_iter()
            .collect();
        if picked.len() > end {
            picked.select_nth_unstable_by(end - 1, cmp);
            picked.truncate(end);
        }
        // Only rows from `start` on are handed out, so only they are sorted.
        if start > 0 && start < picked.len() {
            picked.select_nth_unstable_by(start, cmp);
        }
        let mut rows = picked.split_off(start.min(picked.len()));
        rows.par_sort_unstable_by(cmp);
        rows.into_iter().map(|(_, at)| list[at as usize]).collect()
    }

    /// The first few rows of an order without a kept list: each block keeps
    /// only its first `end` matches by [`Self::compare`], then those few are
    /// sorted. Quicker than numbering every match while `end` is small;
    /// gives the same order.
    fn window_by_comparing(
        &self,
        bits: &[u64],
        key: SortKey,
        descending: bool,
        start: usize,
        end: usize,
    ) -> Vec<u32> {
        let cmp = |a: &u32, b: &u32| {
            let o = self.compare(key, &self.ranks, *a, *b);
            if descending { o.reverse() } else { o }
        };
        let words_per_block = CHUNK / 64;
        let mut picked: Vec<u32> = bits
            .par_chunks(words_per_block)
            .enumerate()
            .flat_map_iter(|(b, words)| {
                let mut ids = Vec::new();
                for (w, &word) in words.iter().enumerate() {
                    let mut x = word;
                    while x != 0 {
                        ids.push(((b * words_per_block + w) * 64) as u32 + x.trailing_zeros());
                        x &= x - 1;
                    }
                }
                if ids.len() > end {
                    ids.select_nth_unstable_by(end - 1, cmp);
                    ids.truncate(end);
                }
                ids
            })
            .collect();
        if picked.len() > end {
            picked.select_nth_unstable_by(end - 1, cmp);
            picked.truncate(end);
        }
        if start > 0 && start < picked.len() {
            picked.select_nth_unstable_by(start, cmp);
        }
        let mut rows = picked.split_off(start.min(picked.len()));
        rows.par_sort_unstable_by(cmp);
        rows
    }

    /// An entry's extension in lower case, as [`Self::cmp_extension`] orders
    /// it, written to `buf`.
    fn folded_extension(&self, id: u32, buf: &mut Vec<u8>) {
        buf.clear();
        fold::fold_into(self.extension(id), buf);
    }

    /// Every distinct extension among the matches, numbered in order.
    fn extension_ranks(
        &self,
        list: &[u32],
        set: &(impl Fn(u32) -> bool + Sync),
    ) -> HashMap<Vec<u8>, u64> {
        let mut distinct: Vec<Vec<u8>> = list
            .par_chunks(CHUNK)
            .map_init(Vec::new, |buf, block| {
                let mut seen: HashSet<Vec<u8>> = HashSet::new();
                for &id in block.iter().filter(|&&id| set(id)) {
                    self.folded_extension(id, buf);
                    if !seen.contains(&buf[..]) {
                        seen.insert(buf.clone());
                    }
                }
                seen
            })
            .reduce(HashSet::new, |mut a, b| {
                a.extend(b);
                a
            })
            .into_iter()
            .collect();
        distinct.par_sort_unstable();
        distinct
            .into_iter()
            .enumerate()
            .map(|(rank, ext)| (ext, rank as u64))
            .collect()
    }

    /// A copy without removed entries. Ids change; lists and ranks follow.
    pub(crate) fn compacted(&self) -> VolumeData {
        let mut new = VolumeData::new(self.info.clone());
        new.cursor = self.cursor.clone();
        new.state = self.state;
        new.order_checked = self.order_checked;
        let mut map = vec![TOP; self.entries.len()];
        let mut pairs = Vec::with_capacity(self.alive());
        for (old_id, e) in self.entries.iter().enumerate() {
            if e.is_dead() {
                continue;
            }
            let s = new.store_name(self.name(old_id as u32));
            let id = new.entries.push(Entry {
                name: s.at,
                name_len: s.len,
                ..*e
            });
            new.set_fold(id, s.fold);
            pairs.push((e.key, id));
            map[old_id] = id;
        }
        new.keys = KeyTable::from_pairs(pairs).expect("live keys are unique");
        let remap = |id: u32| if id == TOP { TOP } else { map[id as usize] };
        for id in 0..new.entries.len() as u32 {
            let e = new.entries.get_mut(id);
            e.parent = remap(e.parent);
        }
        for (&child, &key) in &self.waiting {
            let c = remap(child);
            if c != TOP {
                new.waiting.insert(c, key);
                new.orphans.entry(key).or_default().push(c);
            }
        }
        new.lists = SORT_KEYS.map(|k| {
            self.lists[k.kept()]
                .iter()
                .map(|&id| remap(id))
                .filter(|&id| id != TOP)
                .collect()
        });
        new.folder_order = self
            .folder_order
            .iter()
            .map(|&id| remap(id))
            .filter(|&id| id != TOP)
            .collect();
        new.ranks = Self::ranks_from(&new.folder_order);
        if self.lookup.is_some() {
            new.lookup = Some(new.full_lookup());
        }
        new
    }

    /// Memory held, in bytes, roughly.
    pub(crate) fn memory_bytes(&self) -> usize {
        let entries = self.entries.chunks().len() * CHUNK * size_of::<Entry>();
        let folds = self.folds.capacity() * (size_of::<(u32, (u32, u16))>() + 1);
        let lists: usize = self.lists.iter().map(|l| l.capacity() * 4).sum();
        let ranks = self.ranks.capacity() * (size_of::<(u32, u32)>() + 1)
            + self.folder_order.capacity() * size_of::<u32>();
        let lookup = self.lookup.as_ref().map_or(0, |l| l.capacity() * 4);
        entries + self.names.capacity() + folds + self.keys.memory_bytes() + lists + ranks + lookup
    }
}

/// Finds search terms in names.
pub(crate) struct NameMatcher {
    /// As typed, for match case.
    raw: Vec<Finder<'static>>,
    /// Lower case, otherwise.
    low: Vec<Finder<'static>>,
    /// Every lower-case term is plain English, so it can appear in a plain
    /// English name.
    low_ascii: bool,
    match_case: bool,
}

impl NameMatcher {
    /// All terms must appear in the name.
    pub(crate) fn new(terms: &[String], match_case: bool) -> Self {
        let terms: Vec<&String> = terms.iter().filter(|t| !t.is_empty()).collect();
        let low: Vec<Vec<u8>> = terms.iter().map(|t| fold::fold(t)).collect();
        Self {
            raw: terms
                .iter()
                .map(|t| Finder::new(fold::composed(t).as_bytes()).into_owned())
                .collect(),
            low_ascii: low.iter().all(|l| l.is_ascii()),
            low: low.iter().map(|l| Finder::new(l).into_owned()).collect(),
            match_case,
        }
    }

    pub(crate) fn matches(&self, data: &VolumeData, id: u32, e: &Entry, buf: &mut Vec<u8>) -> bool {
        if self.raw.is_empty() {
            return true;
        }
        let name = data.names.get(e.name, e.name_len);
        if self.match_case {
            let name = data.name(id);
            let name = fold::composed(name);
            let name = name.as_bytes();
            return self.raw.iter().all(|f| f.find(name).is_some());
        }
        if e.is_ascii() {
            if !self.low_ascii {
                return false;
            }
            buf.clear();
            buf.extend_from_slice(name);
            buf.make_ascii_lowercase();
            return self.low.iter().all(|f| f.find(buf).is_some());
        }
        let folded = data.fold_slice(id).unwrap_or(name);
        self.low.iter().all(|f| f.find(folded).is_some())
    }
}

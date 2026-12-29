//! The whole index: every volume, searched together.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use crate::fold;
use crate::volume::{
    ApplyReport, Change, EntryView, NameMatcher, NewEntry, SortKey, VolumeData, VolumeId,
    VolumeInfo, VolumeState,
};

/// Rows handed out per search at most, whatever the request asks.
const MAX_WINDOW: u32 = 100_000;

/// Removed entries are cleared out once there are this many, and at least a
/// quarter of the live ones.
const COMPACT_AT: usize = 100_000;

pub(crate) struct Cell {
    pub data: RwLock<VolumeData>,
    /// One batch of changes at a time per volume.
    pub(crate) writer: Mutex<()>,
    /// Being filled out of sight: not searched, counted or saved. Changed
    /// and read under the lock of the list of volumes only.
    hidden: AtomicBool,
}

impl Cell {
    pub(crate) fn new(data: VolumeData) -> Self {
        Self {
            data: RwLock::new(data),
            writer: Mutex::new(()),
            hidden: AtomicBool::new(false),
        }
    }

    pub(crate) fn is_hidden(&self) -> bool {
        self.hidden.load(Relaxed)
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, VolumeData> {
        self.data.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Every file and folder CenterSearch knows, per volume.
///
/// Searches and changes may run from any number of threads. Sorted lists
/// are rebuilt while searches go on; a search waits for the moment a batch's
/// entries are changed and its lists switched in. That moment grows with the
/// batch, so indexers send changes in modest batches.
#[derive(Default)]
pub struct Index {
    pub(crate) volumes: RwLock<BTreeMap<VolumeId, Arc<Cell>>>,
}

/// A search: every term must appear in the name.
pub struct SearchRequest<'a> {
    pub terms: Vec<String>,
    pub match_case: bool,
    pub sort: SortKey,
    pub descending: bool,
    /// Rows `start` up to, not including, `end`, in sorted order.
    pub start: u32,
    pub end: u32,
    /// Only these volumes; all when `None`.
    pub volumes: Option<Vec<VolumeId>>,
    /// An extra test per entry, for filters the query engine adds. It runs
    /// while the index is locked for reading, so it must not call back into
    /// the index.
    pub filter: Option<&'a EntryFilter<'a>>,
    /// A test that also needs the entry's full path (folder path, the
    /// volume's separator, name). Paths are built only for entries that
    /// pass the terms and `filter`. The same rule as for `filter` applies.
    pub path_filter: Option<&'a PathFilter<'a>>,
    /// Folders the filters ask about with [`EntryView::below`]: each the
    /// folder's full path, folded, followed by the separator.
    pub folders: Vec<Vec<u8>>,
    /// Entries found as well, whatever the terms and the filters say. They
    /// come after all others, in the same order among themselves. The
    /// first test is asked of every entry the search did not find, the
    /// second, with the full path, of those that pass the first.
    pub also: Option<(&'a EntryFilter<'a>, &'a PathFilter<'a>)>,
    /// Asked now and then while entries are looked at: the search ends once
    /// it says `true`, and must be told so from then on.
    pub stop: Option<&'a StopTest<'a>>,
}

/// Whether a search is to end before it is done.
pub type StopTest<'a> = dyn Fn() -> bool + Sync + 'a;

/// A test of one entry.
pub type EntryFilter<'a> = dyn Fn(&EntryView) -> bool + Sync + 'a;

/// A test of one entry and its full path.
pub type PathFilter<'a> = dyn Fn(&EntryView, &str) -> bool + Sync + 'a;

impl SearchRequest<'_> {
    /// Terms split at spaces, name order, first 60 rows.
    pub fn text(text: &str) -> Self {
        Self {
            terms: text.split_whitespace().map(str::to_owned).collect(),
            match_case: false,
            sort: SortKey::Name,
            descending: false,
            start: 0,
            end: 60,
            volumes: None,
            filter: None,
            path_filter: None,
            also: None,
            folders: Vec::new(),
            stop: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub volume: VolumeId,
    pub name: String,
    /// Full path of the containing folder.
    pub folder: String,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub is_dir: bool,
    pub hidden: bool,
    pub system: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResult {
    /// Every match, of which only the asked rows are returned.
    pub total: u64,
    pub rows: Vec<Row>,
    /// A batch of changes was being placed in the sorted lists: changed
    /// entries may have shown in their old places. Searching again shortly
    /// gives the settled order.
    pub settling: bool,
    /// [`SearchRequest::stop`] ended the search: nothing was found out.
    pub stopped: bool,
}

impl Index {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<VolumeId, Arc<Cell>>> {
        self.volumes.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn cell(&self, id: VolumeId) -> Option<Arc<Cell>> {
        self.map().get(&id).cloned()
    }

    /// Adds an empty volume. Refused if the id is taken.
    /// Refused too if the root or label is longer than a saved index allows,
    /// or if there are [`crate::MAX_VOLUMES`] already.
    pub fn add_volume(&self, info: VolumeInfo) -> Result<(), VolumeInfo> {
        self.add(info, false)
    }

    /// [`Index::add_volume`], out of sight: it can be filled and followed as
    /// any other, but is not searched, counted or saved until
    /// [`Index::take_over`].
    pub fn add_hidden_volume(&self, info: VolumeInfo) -> Result<(), VolumeInfo> {
        self.add(info, true)
    }

    fn add(&self, info: VolumeInfo, hidden: bool) -> Result<(), VolumeInfo> {
        if info.root.len() > crate::MAX_ROOT_BYTES || info.label.len() > crate::MAX_LABEL_BYTES {
            return Err(info);
        }
        let mut map = self.volumes.write().unwrap_or_else(PoisonError::into_inner);
        if map.contains_key(&info.id) || map.len() >= crate::MAX_VOLUMES {
            return Err(info);
        }
        let id = info.id;
        let cell = Cell::new(VolumeData::new(info));
        cell.hidden.store(hidden, Relaxed);
        map.insert(id, Arc::new(cell));
        Ok(())
    }

    /// Shows a hidden volume and drops the volumes `old` in one step: every
    /// search sees either them or it. `false`, with nothing changed, when
    /// there is no such volume.
    pub fn take_over(&self, id: VolumeId, old: &[VolumeId]) -> bool {
        let dropped: Vec<Arc<Cell>>;
        {
            let mut map = self.volumes.write().unwrap_or_else(PoisonError::into_inner);
            let Some(cell) = map.get(&id) else {
                return false;
            };
            cell.hidden.store(false, Relaxed);
            let old = old.iter().filter(|v| **v != id);
            dropped = old.filter_map(|v| map.remove(v)).collect();
        }
        // Freed after the lock is let go.
        drop(dropped);
        true
    }

    /// Whether the volume is still out of sight.
    pub fn is_hidden(&self, id: VolumeId) -> bool {
        self.map().get(&id).is_some_and(|c| c.is_hidden())
    }

    /// Drops a volume and everything in it. The rest is untouched.
    pub fn remove_volume(&self, id: VolumeId) -> bool {
        self.volumes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id)
            .is_some()
    }

    /// Every volume, hidden ones too.
    pub fn volumes(&self) -> Vec<VolumeInfo> {
        self.map().values().map(|c| c.read().info.clone()).collect()
    }

    /// Live entries across all volumes searched.
    pub fn len(&self) -> usize {
        let map = self.map();
        let shown = map.values().filter(|c| !c.is_hidden());
        shown.map(|c| c.read().alive()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Memory held by the index, in bytes, roughly.
    pub fn memory_bytes(&self) -> usize {
        self.map().values().map(|c| c.read().memory_bytes()).sum()
    }

    /// Where a volume's indexer stopped.
    pub fn cursor(&self, id: VolumeId) -> Option<Vec<u8>> {
        Some(self.cell(id)?.read().cursor.clone())
    }

    /// Refused (`false`) for an unknown volume or a cursor over
    /// [`crate::MAX_CURSOR_BYTES`].
    pub fn set_cursor(&self, id: VolumeId, cursor: Vec<u8>) -> bool {
        self.set_cursor_if(id, cursor, &|| true)
    }

    /// [`Index::set_cursor`], unless `wanted` says no right before: see
    /// [`Index::replace_if`].
    pub fn set_cursor_if(&self, id: VolumeId, cursor: Vec<u8>, wanted: &dyn Fn() -> bool) -> bool {
        if cursor.len() > crate::MAX_CURSOR_BYTES {
            return false;
        }
        let Some(cell) = self.cell(id) else {
            return false;
        };
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if !wanted() {
            return false;
        }
        cell.data
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .cursor = cursor;
        true
    }

    /// Applies one batch of changes to a volume. `None` if there is no such
    /// volume.
    ///
    /// Entries are updated in one short step, the sorted lists are rebuilt
    /// while searches go on, then switched in. New entries show up in
    /// searches once the switch is done.
    pub fn apply(&self, id: VolumeId, changes: Vec<Change>) -> Option<ApplyReport> {
        self.apply_if(id, changes, &|| true)
    }

    /// [`Index::apply`], unless `wanted` says no right before: see
    /// [`Index::replace_if`].
    pub fn apply_if(
        &self,
        id: VolumeId,
        changes: Vec<Change>,
        wanted: &dyn Fn() -> bool,
    ) -> Option<ApplyReport> {
        let cell = self.cell(id)?;
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        wanted().then(|| Self::apply_to(&cell, changes))
    }

    /// Removes these folders with everything in them, each given by its
    /// names from the volume's top folder; one that is not there is passed
    /// over. `exact`: upper and lower case count. They are looked up and
    /// removed in one step, so no other change comes between. A volume
    /// without the folder-and-name lookup has none afterwards either.
    pub fn remove_folders(&self, id: VolumeId, folders: &[Vec<String>], exact: bool) {
        let Some(cell) = self.cell(id) else {
            return;
        };
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let set_lookup = |lookup| {
            cell.data
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .lookup = lookup;
        };
        let had = cell.read().lookup.is_some();
        if !had {
            let lookup = cell.read().full_lookup();
            set_lookup(Some(lookup));
        }
        let changes: Vec<Change> = {
            let d = cell.read();
            let key_of = |names: &Vec<String>| {
                let mut key = None;
                for name in names {
                    let at = d.find_child(key.unwrap_or(d.info.root_key), name)?;
                    if exact && d.name(d.keys.get(at)?) != name {
                        return None;
                    }
                    key = Some(at);
                }
                key
            };
            let keys = folders.iter().filter_map(key_of);
            keys.map(|key| Change::RemoveTree { key }).collect()
        };
        if !had {
            set_lookup(None);
        }
        if !changes.is_empty() {
            Self::apply_to(&cell, changes);
        }
    }

    /// [`Index::apply`] on a volume whose `writer` is held.
    fn apply_to(cell: &Cell, changes: Vec<Change>) -> ApplyReport {
        let write = || cell.data.write().unwrap_or_else(PoisonError::into_inner);

        let (report, touched) = write().apply_changes(changes);
        if !touched.ids.is_empty() {
            let (lists, lookup) = {
                let d = cell.read();
                let lookup = d.lookup.is_some().then(|| d.updated_lookup(&touched.ids));
                (d.build_lists(&touched, false), lookup)
            };
            let mut d = write();
            d.install(lists);
            if lookup.is_some() {
                d.lookup = lookup;
            }
        }
        let compact = {
            let d = cell.read();
            d.dead >= COMPACT_AT && d.dead * 4 >= d.alive()
        };
        if compact {
            let fresh = cell.read().compacted();
            // The old copy is freed after the lock is let go.
            let old = std::mem::replace(&mut *write(), fresh);
            drop(old);
        }
        report
    }

    /// Replaces everything in a volume with `entries` in one step, keeping
    /// its info, cursor and state. The new contents always have the
    /// folder-and-name lookup: only indexers replace contents, and they
    /// need it. They are built while searches go on and use the old ones;
    /// then they are switched in. `None` if there is no such volume.
    pub fn replace(&self, id: VolumeId, entries: Vec<NewEntry>) -> Option<ApplyReport> {
        self.replace_if(id, entries, &|| true)
    }

    /// [`Index::replace`], unless `wanted` says no right before the switch:
    /// then nothing is changed and `None` is given. No other change of the
    /// volume comes between the question and the switch, so one made after
    /// the answer turned to no is not undone.
    pub fn replace_if(
        &self,
        id: VolumeId,
        entries: Vec<NewEntry>,
        wanted: &dyn Fn() -> bool,
    ) -> Option<ApplyReport> {
        let cell = self.cell(id)?;
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut fresh = {
            let old = cell.read();
            let mut d = VolumeData::new(old.info.clone());
            d.cursor = old.cursor.clone();
            d.state = old.state;
            d.lookup = Some(Vec::new());
            d
        };
        let (report, touched) =
            fresh.apply_changes(entries.into_iter().map(Change::Upsert).collect());
        let lists = fresh.build_lists(&touched, true);
        fresh.install(lists);
        if fresh.lookup.is_some() {
            fresh.lookup = Some(fresh.full_lookup());
        }
        if !wanted() {
            return None;
        }
        let old = std::mem::replace(
            &mut *cell.data.write().unwrap_or_else(PoisonError::into_inner),
            fresh,
        );
        drop(old);
        Some(report)
    }

    /// Turns the folder-and-name lookup of a volume on or off. Indexers that
    /// learn of changes by path, not by key, turn it on. `false` for an
    /// unknown volume.
    pub fn set_lookup(&self, id: VolumeId, on: bool) -> bool {
        let Some(cell) = self.cell(id) else {
            return false;
        };
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let lookup = on.then(|| cell.read().full_lookup());
        cell.data
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup = lookup;
        true
    }

    /// The key of the entry called `name` in the folder with `parent_key`
    /// (the volume's `root_key` for its top folder), upper and lower case
    /// aside; an exact match is preferred. `None` if there is none, or the
    /// volume has no lookup.
    pub fn find_child(&self, id: VolumeId, parent_key: u64, name: &str) -> Option<u64> {
        self.cell(id)?.read().find_child(parent_key, name)
    }

    /// The key of the entry at `names` below the volume's root, one name
    /// per folder level. The root itself for no names.
    pub fn find_path(&self, id: VolumeId, names: &[&str]) -> Option<u64> {
        let cell = self.cell(id)?;
        let d = cell.read();
        let mut key = d.info.root_key;
        for name in names {
            key = d.find_child(key, name)?;
        }
        Some(key)
    }

    /// Whether the way along `names` below the volume's root ends at an
    /// entry that holds nothing: the folder itself, or one on the way, as a
    /// link or an unread folder is listed. Works without the lookup, by
    /// going through all entries once per name.
    pub fn ends_empty(&self, id: VolumeId, names: &[&str]) -> bool {
        self.cell(id).is_some_and(|c| c.read().ends_empty(names))
    }

    /// Whether the entry with `key` is a folder. `None` if there is none.
    pub fn is_folder(&self, id: VolumeId, key: u64) -> Option<bool> {
        let cell = self.cell(id)?;
        let d = cell.read();
        let i = d.keys.get(key)?;
        Some(d.entry(i).is_dir())
    }

    /// The key of the folder the entry with `key` is in, and the entry's
    /// name. `None` if there is no such entry.
    pub fn folder_and_name(&self, id: VolumeId, key: u64) -> Option<(u64, String)> {
        let cell = self.cell(id)?;
        let d = cell.read();
        let i = d.keys.get(key)?;
        let parent = d.entry(i).parent;
        let folder = if parent == crate::volume::TOP {
            d.info.root_key
        } else {
            d.entry(parent).key
        };
        Some((folder, d.name(i).to_owned()))
    }

    /// The highest key in use in a volume. `None` if it is empty or unknown.
    pub fn max_key(&self, id: VolumeId) -> Option<u64> {
        self.cell(id)?.read().max_key()
    }

    pub fn state(&self, id: VolumeId) -> Option<VolumeState> {
        Some(self.cell(id)?.read().state)
    }

    /// `false` for an unknown volume.
    pub fn set_state(&self, id: VolumeId, state: VolumeState) -> bool {
        let Some(cell) = self.cell(id) else {
            return false;
        };
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        cell.data
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .state = state;
        true
    }

    /// Changes the state only if `f`, given the current one, returns a new
    /// one; nobody else changes it in between. `false` for an unknown
    /// volume or when `f` returned `None`.
    pub fn update_state(
        &self,
        id: VolumeId,
        f: impl FnOnce(VolumeState) -> Option<VolumeState>,
    ) -> bool {
        let Some(cell) = self.cell(id) else {
            return false;
        };
        let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut d = cell.data.write().unwrap_or_else(PoisonError::into_inner);
        match f(d.state) {
            Some(s) => {
                d.state = s;
                true
            }
            None => false,
        }
    }

    /// Live entries and memory of one volume.
    pub fn volume_stats(&self, id: VolumeId) -> Option<(usize, usize)> {
        let cell = self.cell(id)?;
        let d = cell.read();
        Some((d.alive(), d.memory_bytes()))
    }

    /// Checks every volume's sorted lists against a fresh comparison and
    /// sorts again any found out of order. Returns how many were.
    ///
    /// A saved file's checksum only catches accidental damage; a file
    /// written by a faulty version, or altered on purpose, could hold lists
    /// out of order. A loaded index is usable at once, so run this right
    /// after [`Index::load`], on a background thread: 10 million entries
    /// take about half a second.
    /// Searches go on meanwhile.
    pub fn check_orders(&self) -> usize {
        let cells: Vec<Arc<Cell>> = self.map().values().cloned().collect();
        let mut repaired = 0;
        for cell in cells {
            let _w = cell.writer.lock().unwrap_or_else(PoisonError::into_inner);
            let checked = cell.read().checked_orders();
            let mut d = cell.data.write().unwrap_or_else(PoisonError::into_inner);
            if let Some((n, lists)) = checked {
                repaired += n;
                d.install(lists);
            }
            d.order_checked = true;
        }
        repaired
    }

    pub fn search(&self, req: &SearchRequest<'_>) -> SearchResult {
        let start = req.start as usize;
        let end = req.end.min(req.start.saturating_add(MAX_WINDOW)) as usize;
        let matcher = NameMatcher::new(&req.terms, req.match_case);

        let cells: Vec<Arc<Cell>> = self
            .map()
            .iter()
            .filter(|(id, c)| !c.is_hidden() && req.volumes.as_ref().is_none_or(|v| v.contains(id)))
            .map(|(_, c)| c.clone())
            .collect();
        // Read locks in volume order; writers take one volume at a time.
        let guards: Vec<RwLockReadGuard<'_, VolumeData>> = cells.iter().map(|c| c.read()).collect();

        let settling = guards.iter().any(|d| d.settling);
        // No rows asked for: only the total is counted.
        let (start, end) = if start >= end { (0, 0) } else { (start, end) };
        // The matches of each volume, then those only `also` finds.
        let mut found: [Vec<Vec<u64>>; 2] = Default::default();
        for data in guards.iter() {
            let data: &VolumeData = data;
            let below: Vec<_> = req.folders.iter().map(|f| data.below(f)).collect();
            let test = |id: u32, e: &crate::volume::Entry, s: &mut crate::volume::Scratch| {
                matcher.matches(data, id, e, &mut s.buf)
                    && req.filter.is_none_or(|f| f(&data.view_below(id, &below)))
                    && req
                        .path_filter
                        .is_none_or(|f| f(&data.view_below(id, &below), data.full_path(id, s)))
            };
            let bits = data.match_bits(&test, req.stop);
            if let Some((quick, with_path)) = req.also {
                let is_there = |id: u32| bits[(id >> 6) as usize] >> (id & 63) & 1 == 1;
                let test = |id: u32, _: &crate::volume::Entry, s: &mut crate::volume::Scratch| {
                    let view = data.view_below(id, &below);
                    quick(&view) && !is_there(id) && with_path(&view, data.full_path(id, s))
                };
                found[1].push(data.match_bits(&test, req.stop));
            }
            found[0].push(bits);
            if req.stop.is_some_and(|s| s()) {
                return SearchResult {
                    stopped: true,
                    ..SearchResult::default()
                };
            }
        }

        let mut total = 0;
        let mut rows_ids: Vec<(usize, u32)> = Vec::new();
        for bits in found.iter().filter(|bits| !bits.is_empty()) {
            let ones = bits.iter().flatten().map(|w| w.count_ones() as usize);
            let count: usize = ones.sum();
            // The part of the rows asked for that lies in these.
            let from = start.saturating_sub(total).min(count);
            let to = end.saturating_sub(total).min(count);
            total += count;
            if from >= to {
                continue;
            }
            let one = guards.len() == 1;
            let mut windows: Vec<Vec<u32>> = guards
                .iter()
                .zip(bits)
                .map(|(d, b)| d.window(b, req.sort, req.descending, if one { from } else { 0 }, to))
                .collect();
            if one {
                rows_ids.extend(windows.remove(0).into_iter().map(|id| (0, id)));
            } else {
                rows_ids.extend(merge_volumes(
                    &guards,
                    req.sort,
                    req.descending,
                    &windows,
                    from,
                    to,
                ));
            }
        }

        let rows = rows_ids
            .into_iter()
            .map(|(v, id)| {
                let data = &guards[v];
                let e = *data.entry(id);
                let view = data.view(id);
                Row {
                    volume: data.info.id,
                    name: view.name.to_owned(),
                    folder: data.folder_path(e.parent),
                    size: e.size,
                    modified: e.modified,
                    created: e.created,
                    is_dir: view.is_dir,
                    hidden: view.hidden,
                    system: view.system,
                }
            })
            .collect();
        SearchResult {
            total: total as u64,
            rows,
            settling,
            stopped: false,
        }
    }
}

/// Rows `start` to `end` of several volumes' sorted windows, ordered the
/// same way each volume orders its own.
///
/// The windows are walked side by side, always taking the first of their
/// front entries, so rows before `start` are skipped without being copied.
/// Folder paths are built once per folder compared.
fn merge_volumes(
    guards: &[RwLockReadGuard<'_, VolumeData>],
    key: SortKey,
    descending: bool,
    windows: &[Vec<u32>],
    start: usize,
    end: usize,
) -> Vec<(usize, u32)> {
    let mut paths: HashMap<(usize, u32), Vec<u8>> = HashMap::new();
    let mut cmp = |a: (usize, u32), b: (usize, u32)| {
        let o = compare_across(guards, &mut paths, key, a, b);
        if descending { o.reverse() } else { o }
    };
    let mut heads = vec![0usize; windows.len()];

    // Skip the first `start` rows in large steps. With `left` rows still to
    // skip and m windows, look `step = left / m` rows ahead in each window;
    // the window whose row there comes first can skip that many, since
    // fewer than m * step <= left rows of all windows can come before it.
    let mut left = start;
    while left > 0 {
        let step = (left / windows.len()).max(1);
        let mut best: Option<((usize, u32), usize)> = None;
        for (v, window) in windows.iter().enumerate() {
            let n = step.min(window.len() - heads[v]);
            if n == 0 {
                continue;
            }
            let here = (v, window[heads[v] + n - 1]);
            if best.is_none_or(|(b, _)| cmp(here, b) == Ordering::Less) {
                best = Some((here, n));
            }
        }
        let Some(((v, _), n)) = best else {
            break;
        };
        heads[v] += n;
        left -= n;
    }

    let mut out = Vec::with_capacity(end.saturating_sub(start));
    let mut seen = start - left;
    while seen < end {
        let mut best: Option<(usize, u32)> = None;
        for (v, window) in windows.iter().enumerate() {
            let Some(&id) = window.get(heads[v]) else {
                continue;
            };
            best = match best {
                Some(b) if cmp((v, id), b) != Ordering::Less => Some(b),
                _ => Some((v, id)),
            };
        }
        let Some((v, id)) = best else {
            break;
        };
        if seen >= start {
            out.push((v, id));
        }
        heads[v] += 1;
        seen += 1;
    }
    out
}

/// Orders entries of two volumes: the volume's own order, with folder paths
/// compared first when sorting by path, and the volume as the last tie.
fn compare_across(
    guards: &[RwLockReadGuard<'_, VolumeData>],
    paths: &mut HashMap<(usize, u32), Vec<u8>>,
    key: SortKey,
    (va, a): (usize, u32),
    (vb, b): (usize, u32),
) -> Ordering {
    let (da, db): (&VolumeData, &VolumeData) = (&guards[va], &guards[vb]);
    let (ea, eb) = (*da.entry(a), *db.entry(b));
    let primary = match key {
        SortKey::Name => Ordering::Equal,
        SortKey::Path => {
            for (v, d, folder) in [(va, da, ea.parent), (vb, db, eb.parent)] {
                paths.entry((v, folder)).or_insert_with(|| {
                    let mut p = fold::fold(&d.info.root);
                    p.push(0);
                    p.extend(d.folded_folder_path(folder));
                    p
                });
            }
            paths[&(va, ea.parent)]
                .cmp(&paths[&(vb, eb.parent)])
                .then(va.cmp(&vb))
                .then(da.rank_of(ea.parent).cmp(&db.rank_of(eb.parent)))
        }
        SortKey::Size => { ea.size }.cmp(&{ eb.size }),
        SortKey::Modified => { ea.modified }.cmp(&{ eb.modified }),
        SortKey::Created => { ea.created }.cmp(&{ eb.created }),
        SortKey::Extension => da.cmp_extension_with(a, db, b),
        SortKey::Attributes => da.attribute_bits(a).cmp(&db.attribute_bits(b)),
    };
    primary
        .then_with(|| da.cmp_fold_with(a, db, b))
        .then_with(|| da.name_bytes(a).cmp(db.name_bytes(b)))
        .then((va, a).cmp(&(vb, b)))
}

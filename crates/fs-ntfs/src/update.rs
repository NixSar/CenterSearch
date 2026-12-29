//! Turns a batch of changed file records into index changes.
//!
//! The change journal names the records that changed; each one is read
//! again as NTFS holds it now, and the index is made to match: every name
//! of a file in use whose folder is listed is added or replaced, names it
//! no longer has are removed, and a file or folder gone is removed with
//! everything inside it. A folder moved or renamed is one change; what it
//! holds follows it, since entries name their folder by key.

use std::collections::{HashMap, HashSet};
use std::io;

use index_store::ignore::{Ignored, Standing};
use index_store::{Change, Index, NewEntry, VolumeId};

use crate::journal::Changed;
use crate::read::LeftOut;
use crate::record::{FIRST_USER, MAX_NAMES, NAME_SHIFT, RECORD_NUMBER, ROOT, Record, key};
use crate::source::Now;

struct Batch<'a> {
    index: &'a Index,
    volume: VolumeId,
    /// The record number of the folder listed: [`ROOT`] for a whole drive.
    top: u64,
    /// Excluded folders, each as its names from the top folder in lower
    /// case.
    excluded: Vec<Vec<String>>,
    /// The list of temporary and system files.
    ignored: &'a Ignored,
    /// Folders added or kept in this batch, not yet in the index.
    folders: HashMap<u64, Standing>,
    /// The same folders by their folder and lower-case name.
    folder_names: HashMap<(u64, String), u64>,
    /// Records removed in this batch, still in the index.
    removed: HashSet<u64>,
    /// The highest name number any key of the volume carries: a file's
    /// names past its first that are not listed leave gaps, so its keys
    /// are looked for up to this one.
    last_name: u64,
    out: Vec<Change>,
    /// Folders removed with what they hold, after every other change of
    /// the batch, so a folder moved out of one first goes along.
    trees: Vec<u64>,
    /// Names the index cannot hold.
    unnamed: u64,
    /// Folders listed in this batch that were not listed before.
    entered: Vec<u64>,
}

impl Batch<'_> {
    fn listed_folder(&self, key: u64) -> bool {
        key == self.top
            || self.folders.contains_key(&key)
            || !self.removed.contains(&(key & RECORD_NUMBER))
                && self.index.is_folder(self.volume, key) == Some(true)
    }

    fn listed(&self, key: u64) -> bool {
        !self.removed.contains(&(key & RECORD_NUMBER))
            && self.index.is_folder(self.volume, key).is_some()
    }

    /// Whether the folder called `name` in folder `parent` is an excluded
    /// one, its folders made in this batch included.
    fn is_excluded(&self, parent: u64, name: &str) -> bool {
        let name = name.to_lowercase();
        self.excluded.iter().any(|parts| {
            let Some((last, above)) = parts.split_last() else {
                return false;
            };
            *last == name
                && above
                    .iter()
                    .try_fold(self.top, |at, part| {
                        self.folder_names
                            .get(&(at, part.clone()))
                            .copied()
                            .or_else(|| self.index.find_child(self.volume, at, part))
                    })
                    .is_some_and(|p| p == parent)
        })
    }

    /// How a listed folder stands to the list, as the index has it, or with
    /// the folders of this batch where `now`. `None` when it is on it.
    fn standing(&self, folder: u64, now: bool) -> Option<Standing> {
        if self.ignored.is_empty() {
            return Some(Standing::default());
        }
        let mut names = Vec::new();
        let mut at = folder;
        let from = loop {
            if at == self.top {
                break self.ignored.top();
            }
            if let Some(standing) = self.folders.get(&at).filter(|_| now) {
                break standing.clone();
            }
            let (above, name) = self.index.folder_and_name(self.volume, at)?;
            names.push(name);
            at = above;
        };
        let mut names = names.iter().rev();
        names.try_fold(from, |at, name| self.ignored.enter(&at, name))
    }

    /// Whether the folder `n`, listed already, has another place now where
    /// other files in it are left out.
    fn stands_apart(&self, n: u64, parent: u64, name: &str, now: &Standing) -> bool {
        let Some((folder, old)) = self.index.folder_and_name(self.volume, n) else {
            return true;
        };
        (folder, old.as_str()) != (parent, name)
            && (self.standing(n, false).as_ref() != Some(now)
                || self.excluded_below(folder, &old, false)
                || self.excluded_below(parent, name, true))
    }

    /// Whether an excluded folder lies somewhere below the folder called
    /// `name` in folder `parent`, by the names the index has, or with those
    /// of this batch where `now`.
    fn excluded_below(&self, parent: u64, name: &str, now: bool) -> bool {
        let name = name.to_lowercase();
        self.excluded.iter().any(|parts| {
            let mut at = self.top;
            for part in parts.split_last().map_or(&[][..], |(_, above)| above) {
                if at == parent && *part == name {
                    return true;
                }
                let new = self.folder_names.get(&(at, part.clone())).copied();
                let next = new.filter(|_| now);
                match next.or_else(|| self.index.find_child(self.volume, at, part)) {
                    Some(key) => at = key,
                    None => return false,
                }
            }
            false
        })
    }

    /// Removes record `n` with everything inside it.
    fn remove(&mut self, n: u64) {
        if self.folders.remove(&n).is_some() || self.index.is_folder(self.volume, n) == Some(true) {
            self.trees.push(n);
        } else {
            for i in 0..=self.last_name {
                if self.listed(key(n, i)) {
                    self.out.push(Change::Remove { key: key(n, i) });
                }
            }
        }
        self.removed.insert(n);
    }

    /// Lists record `n` as it is now. `false` when a folder cannot be
    /// listed yet: its own folder is not listed (it may come later in the
    /// batch).
    fn put(&mut self, n: u64, r: &Record) -> bool {
        let standard = r.standard.unwrap_or_default();
        let mut kept = Vec::new();
        let mut inside = Standing::default();
        for (i, name) in r.names.iter().enumerate().take(MAX_NAMES as usize) {
            let Some(text) = &name.name else {
                self.unnamed += 1;
                continue;
            };
            if !self.listed_folder(name.parent) {
                continue;
            }
            if r.is_dir && self.is_excluded(name.parent, text) {
                continue;
            }
            let folder = self.standing(name.parent, true);
            let Some(standing) = folder.and_then(|f| self.ignored.enter(&f, text)) else {
                continue;
            };
            if i == 0 {
                inside = standing;
            }
            kept.push(i as u64);
            self.out.push(Change::Upsert(NewEntry {
                key: key(n, i as u64),
                parent: name.parent,
                name: text.clone(),
                size: if r.is_dir { 0 } else { r.size.unwrap_or(0) },
                modified: standard.modified,
                created: standard.created,
                is_dir: r.is_dir,
                hidden: standard.hidden,
                system: standard.system,
            }));
        }
        if r.is_dir && !kept.contains(&0) {
            return false;
        }
        if r.is_dir {
            let parent = r.names[0].parent;
            let text = r.names[0].name.as_deref().unwrap_or("");
            let new = !self.folders.contains_key(&n) && !self.listed(n);
            if new || self.stands_apart(n, parent, text, &inside) {
                self.entered.push(n);
            }
            self.folders.insert(n, inside);
            self.folder_names.insert((parent, text.to_lowercase()), n);
        }
        self.removed.remove(&n);
        // Names it no longer has.
        let names = (r.names.len() as u64)
            .max(self.last_name + 1)
            .min(MAX_NAMES);
        for i in 0..names {
            if !kept.contains(&i) && self.listed(key(n, i)) {
                self.out.push(Change::Remove { key: key(n, i) });
            }
        }
        true
    }
}

/// What a batch gives the index.
pub(crate) struct Changes {
    pub changes: Vec<Change>,
    pub unnamed: u64,
    /// Records that could not be read.
    pub damaged: u64,
    /// Folders now listed that were not before: made, or moved in from
    /// where nothing is listed (an excluded folder), in which case what
    /// they hold is not listed yet. Also those moved to where other files
    /// in them are left out.
    pub entered: Vec<u64>,
}

/// The highest name number any key of the volume carries.
fn last_name(index: &Index, volume: VolumeId) -> u64 {
    let highest = index.max_key(volume).map_or(0, |k| k >> NAME_SHIFT);
    highest.min(MAX_NAMES - 1)
}

/// The records to read again for what the journal named, and those made
/// where they are listed. A folder's times change with what it holds, which
/// the journal names alone, so the folders are among them. With one folder
/// listed (`top`), what neither is listed nor lies in a listed folder is
/// passed over: a folder moved in later is listed with all it holds.
pub(crate) fn to_read(
    index: &Index,
    volume: VolumeId,
    top: u64,
    changed: &[Changed],
) -> (Vec<u64>, HashSet<u64>) {
    let mut numbers = Vec::new();
    let mut made = HashSet::new();
    // Read because of this batch: what they hold may be listed after it.
    let mut taken = HashSet::new();
    let last_name = last_name(index, volume);
    for c in changed {
        let inside = top == ROOT
            || c.parent == top
            || taken.contains(&c.parent)
            || index.is_folder(volume, c.parent) == Some(true);
        let listed = || {
            taken.contains(&c.file)
                || (0..=last_name).any(|i| index.is_folder(volume, key(c.file, i)).is_some())
        };
        if inside || listed() {
            taken.insert(c.file);
        } else if !c.linked {
            continue;
        }
        numbers.push(c.file);
        if inside {
            numbers.push(c.parent);
            if c.created {
                made.insert(c.file);
            }
        }
    }
    (numbers, made)
}

/// The folder with record number `folder` and those above it, when `names`
/// lead to it from the drive's top folder; `None` when they do not, as with
/// a folder reached through a link.
pub(crate) fn way_to(
    names: &[String],
    folder: u64,
    current: &mut dyn FnMut(u64) -> io::Result<Now>,
) -> io::Result<Option<Vec<u64>>> {
    let mut way = Vec::new();
    let mut at = folder;
    for name in names.iter().rev() {
        let Now::Is(r) = current(at)? else {
            return Ok(None);
        };
        let Some(own) = r.names.first().filter(|_| r.is_dir) else {
            return Ok(None);
        };
        let same = |n: &String| n.to_lowercase() == name.to_lowercase();
        if !own.name.as_ref().is_some_and(same) {
            return Ok(None);
        }
        way.push(at);
        at = own.parent;
    }
    Ok((at == ROOT).then_some(way))
}

/// The index changes for the records in `changed` (in the order the
/// journal named them, repeats allowed). `current` reads a record as NTFS
/// holds it now. `top`: the record number of the folder listed. `left_out`:
/// what is not listed.
pub(crate) fn changes(
    index: &Index,
    volume: VolumeId,
    top: u64,
    left_out: &LeftOut,
    changed: &[u64],
    current: &mut dyn FnMut(u64) -> io::Result<Now>,
) -> io::Result<Changes> {
    let mut seen = HashSet::new();
    let mut records = Vec::new();
    for &n in changed {
        if n >= FIRST_USER && n != top && seen.insert(n) {
            records.push((n, current(n)?));
        }
    }
    let mut b = Batch {
        index,
        volume,
        top,
        excluded: left_out
            .folders
            .iter()
            .map(|parts| parts.iter().map(|p| p.to_lowercase()).collect())
            .collect(),
        ignored: &left_out.ignored,
        folders: HashMap::new(),
        folder_names: HashMap::new(),
        removed: HashSet::new(),
        last_name: last_name(index, volume),
        out: Vec::new(),
        trees: Vec::new(),
        unnamed: 0,
        entered: Vec::new(),
    };
    // Gone first, so a name freed in this batch can be taken by another
    // (folders gone are taken out last, see `Batch::trees`).
    let mut waiting = Vec::new();
    let mut damaged = 0;
    for (n, r) in records {
        match r {
            Now::Gone => b.remove(n),
            Now::Is(r) => waiting.push((n, r)),
            Now::Damaged => damaged += 1,
        }
    }
    // Folders as soon as their own folder is listed, which may be made
    // later in the same batch; then files.
    loop {
        let before = waiting.len();
        let mut later = Vec::new();
        for (n, r) in waiting {
            // Files wait for every folder.
            if !(r.is_dir && b.put(n, &r)) {
                later.push((n, r));
            }
        }
        waiting = later;
        let folders_left = waiting.iter().filter(|(_, r)| r.is_dir).count();
        if folders_left == 0 || waiting.len() == before {
            break;
        }
    }
    for (n, r) in waiting {
        if r.is_dir {
            // Its folder is not listed: excluded, NTFS's own, or gone.
            b.remove(n);
        } else {
            b.put(n, &r);
        }
    }
    let trees = std::mem::take(&mut b.trees);
    b.out
        .extend(trees.into_iter().map(|key| Change::RemoveTree { key }));
    Ok(Changes {
        changes: b.out,
        unnamed: b.unnamed,
        damaged,
        entered: b.entered,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{Name, Standard};
    use index_store::VolumeInfo;
    use std::collections::HashMap;

    const V: VolumeId = VolumeId(1);

    fn file(parent: u64, name: &str) -> Record {
        Record {
            standard: Some(Standard::default()),
            names: vec![Name {
                parent,
                name: Some(name.into()),
            }],
            size: Some(1),
            ..Record::default()
        }
    }

    fn folder(parent: u64, name: &str) -> Record {
        Record {
            is_dir: true,
            size: None,
            ..file(parent, name)
        }
    }

    fn entry(key: u64, parent: u64, name: &str, is_dir: bool) -> NewEntry {
        NewEntry {
            key,
            parent,
            name: name.into(),
            size: 0,
            modified: 0,
            created: 0,
            is_dir,
            hidden: false,
            system: false,
        }
    }

    /// An index holding: docs (20) with a.txt (21) and b.txt (22, also
    /// named c.txt at the top), and old (23) with deep (24) with x (25).
    fn index() -> Index {
        let index = Index::new();
        index
            .add_volume(VolumeInfo {
                id: V,
                root: r"G:\".into(),
                separator: '\\',
                label: "test".into(),
                root_key: ROOT,
            })
            .unwrap();
        index.set_lookup(V, true);
        index.replace(
            V,
            vec![
                entry(20, ROOT, "docs", true),
                entry(21, 20, "a.txt", false),
                entry(22, 20, "b.txt", false),
                entry(key(22, 1), ROOT, "c.txt", false),
                entry(23, ROOT, "old", true),
                entry(24, 23, "deep", true),
                entry(25, 24, "x", false),
            ],
        );
        index
    }

    /// Applies the batch for `now` (`None`: not in use).
    fn run(index: &Index, excluded: &[&str], now: Vec<(u64, Option<Record>)>) -> u64 {
        let changed: Vec<u64> = now.iter().map(|(n, _)| *n).collect();
        let map: HashMap<u64, Option<Record>> = now.into_iter().collect();
        let excluded: Vec<Vec<String>> = excluded
            .iter()
            .map(|p| p.split('\\').map(String::from).collect())
            .collect();
        let excluded = LeftOut::folders(&excluded);
        let c = changes(index, V, ROOT, &excluded, &changed, &mut |n| {
            Ok(match map.get(&n).cloned().flatten() {
                Some(r) => Now::Is(r),
                None => Now::Gone,
            })
        })
        .unwrap();
        index.apply(V, c.changes);
        c.unnamed
    }

    fn at(index: &Index, path: &str) -> Option<u64> {
        let names: Vec<&str> = path.split('\\').collect();
        index.find_path(V, &names)
    }

    #[test]
    fn a_new_file_is_listed_in_its_folder() {
        let index = index();
        run(&index, &[], vec![(30, Some(file(20, "new.txt")))]);
        assert_eq!(at(&index, r"docs\new.txt"), Some(30));
    }

    #[test]
    fn a_renamed_file_keeps_its_key_under_the_new_name() {
        let index = index();
        run(&index, &[], vec![(21, Some(file(20, "renamed.txt")))]);
        assert_eq!(at(&index, r"docs\renamed.txt"), Some(21));
        assert_eq!(at(&index, r"docs\a.txt"), None);
    }

    #[test]
    fn a_removed_folder_goes_with_everything_inside() {
        let index = index();
        run(&index, &[], vec![(23, None)]);
        assert_eq!(at(&index, "old"), None);
        assert_eq!(index.is_folder(V, 25), None);
    }

    #[test]
    fn folders_listed_anew_are_named() {
        let index = index();
        let changed = vec![
            (40, Some(folder(ROOT, "new"))),
            (24, Some(folder(20, "deep"))),
        ];
        let ids: Vec<u64> = changed.iter().map(|(n, _)| *n).collect();
        let map: HashMap<u64, Option<Record>> = changed.into_iter().collect();
        let all = LeftOut::default();
        let c = changes(&index, V, ROOT, &all, &ids, &mut |n| {
            Ok(Now::Is(map[&n].clone().unwrap()))
        })
        .unwrap();
        assert_eq!(c.entered, vec![40]);
    }

    #[test]
    fn a_moved_folder_takes_its_contents_along() {
        let index = index();
        run(&index, &[], vec![(24, Some(folder(20, "deep")))]);
        assert_eq!(at(&index, r"docs\deep\x"), Some(25));
        assert_eq!(at(&index, r"old\deep"), None);
    }

    #[test]
    fn a_new_folder_and_what_it_holds_in_one_batch_in_any_order() {
        let index = index();
        run(
            &index,
            &[],
            vec![
                (42, Some(file(41, "inside.txt"))),
                (41, Some(folder(40, "inner"))),
                (40, Some(folder(ROOT, "outer"))),
            ],
        );
        assert_eq!(at(&index, r"outer\inner\inside.txt"), Some(42));
    }

    #[test]
    fn a_hard_link_removed_takes_its_name_away() {
        let index = index();
        run(&index, &[], vec![(22, Some(file(20, "b.txt")))]);
        assert_eq!(at(&index, r"docs\b.txt"), Some(22));
        assert_eq!(at(&index, "c.txt"), None);
    }

    #[test]
    fn a_hard_link_added_is_a_second_name() {
        let index = index();
        let mut r = file(20, "a.txt");
        r.names.push(Name {
            parent: ROOT,
            name: Some("link.txt".into()),
        });
        run(&index, &[], vec![(21, Some(r))]);
        assert_eq!(at(&index, "link.txt"), Some(key(21, 1)));
        assert_eq!(at(&index, r"docs\a.txt"), Some(21));
    }

    #[test]
    fn a_removed_file_loses_every_name() {
        let index = index();
        run(&index, &[], vec![(22, None)]);
        assert_eq!(at(&index, r"docs\b.txt"), None);
        assert_eq!(at(&index, "c.txt"), None);
    }

    #[test]
    fn excluded_folders_and_their_contents_stay_out() {
        let index = index();
        run(
            &index,
            &[r"docs\skip"],
            vec![
                (50, Some(folder(20, "Skip"))),
                (51, Some(file(50, "hidden.txt"))),
            ],
        );
        assert_eq!(at(&index, r"docs\Skip"), None);
        assert_eq!(index.is_folder(V, 51), None);
        // A folder moved into the excluded one leaves the list.
        run(
            &index,
            &[r"docs\skip"],
            vec![(24, Some(folder(50, "deep")))],
        );
        assert_eq!(index.is_folder(V, 24), None);
        assert_eq!(index.is_folder(V, 25), None);
    }

    #[test]
    fn ntfs_own_files_and_what_extend_holds_stay_out() {
        let index = index();
        run(
            &index,
            &[],
            vec![
                (11, Some(folder(ROOT, "$Extend"))),
                (60, Some(file(11, "$UsnJrnl"))),
            ],
        );
        assert_eq!(at(&index, "$Extend"), None);
        assert_eq!(index.is_folder(V, 60), None);
    }

    #[test]
    fn a_name_freed_and_taken_in_one_batch() {
        let index = index();
        // a.txt removed, b.txt renamed to a.txt.
        run(&index, &[], vec![(21, None), (22, Some(file(20, "a.txt")))]);
        assert_eq!(at(&index, r"docs\a.txt"), Some(22));
    }

    #[test]
    fn a_folder_moved_out_of_one_removed_in_the_same_batch_keeps_its_contents() {
        let index = index();
        // old\deep moved to docs\deep, then old removed.
        run(
            &index,
            &[],
            vec![(24, Some(folder(20, "deep"))), (23, None)],
        );
        assert_eq!(at(&index, r"docs\deep\x"), Some(25));
        assert_eq!(at(&index, "old"), None);
        // And in the other order.
        let index = self::index();
        run(
            &index,
            &[],
            vec![(23, None), (24, Some(folder(20, "deep")))],
        );
        assert_eq!(at(&index, r"docs\deep\x"), Some(25));
    }

    #[test]
    fn a_folder_name_freed_and_taken_in_one_batch() {
        let index = index();
        // old removed, docs renamed to old.
        run(
            &index,
            &[],
            vec![(23, None), (20, Some(folder(ROOT, "old")))],
        );
        assert_eq!(at(&index, r"old\a.txt"), Some(21));
        assert_eq!(index.is_folder(V, 25), None);
    }

    #[test]
    fn a_removed_file_loses_its_names_past_one_not_listed() {
        let index = index();
        // b.txt's name 1 lies in no listed folder; name 2 does.
        index.apply(
            V,
            vec![
                Change::Remove { key: key(22, 1) },
                Change::Upsert(entry(key(22, 2), 23, "d.txt", false)),
            ],
        );
        run(&index, &[], vec![(22, None)]);
        assert_eq!(at(&index, r"docs\b.txt"), None);
        assert_eq!(at(&index, r"old\d.txt"), None);
    }

    #[test]
    fn a_name_past_one_not_listed_is_taken_away_when_dropped() {
        let index = index();
        index.apply(
            V,
            vec![
                Change::Remove { key: key(22, 1) },
                Change::Upsert(entry(key(22, 2), 23, "d.txt", false)),
            ],
        );
        run(&index, &[], vec![(22, Some(file(20, "b.txt")))]);
        assert_eq!(at(&index, r"docs\b.txt"), Some(22));
        assert_eq!(at(&index, r"old\d.txt"), None);
    }

    #[test]
    fn an_excluded_folder_made_with_its_parent_stays_out() {
        let index = index();
        run(
            &index,
            &[r"proj\build"],
            vec![
                (61, Some(folder(60, "build"))),
                (62, Some(file(61, "out.bin"))),
                (60, Some(folder(ROOT, "proj"))),
            ],
        );
        assert_eq!(at(&index, "proj"), Some(60));
        assert_eq!(index.is_folder(V, 61), None);
        assert_eq!(index.is_folder(V, 62), None);
    }

    /// The excluded folder is a place: what is moved away from it with the
    /// folder around it is listed, and what comes there is not.
    #[test]
    fn a_folder_around_an_excluded_one_is_named_when_it_moves() {
        let index = index();
        let left_out = LeftOut::folders(&[vec!["old".to_owned(), "skip".to_owned()]]);
        let entered = |n: u64, r: Record| {
            let c = changes(&index, V, ROOT, &left_out, &[n], &mut |_| {
                Ok(Now::Is(r.clone()))
            })
            .unwrap();
            index.apply(V, c.changes);
            c.entered
        };
        assert_eq!(entered(24, folder(23, "deeper")), [], "nothing is out");
        assert_eq!(entered(23, folder(ROOT, "new")), [23]);
        assert_eq!(entered(23, folder(ROOT, "new")), []);
        assert_eq!(entered(23, folder(ROOT, "Old")), [23]);
    }

    /// What is on the list stays out, and a folder whose files are left out
    /// at one place and not at another is named, so that they are read anew.
    #[cfg(windows)]
    #[test]
    fn listed_files_stay_out_wherever_they_come_from() {
        use std::path::Path;
        let index = index();
        let c = Path::new(r"C:\");
        let left_out = LeftOut {
            folders: Vec::new(),
            ignored: Ignored::new(c, c),
        };
        let run = |now: Vec<(u64, Record)>| {
            let ids: Vec<u64> = now.iter().map(|(n, _)| *n).collect();
            let map: HashMap<u64, Record> = now.into_iter().collect();
            let c = changes(&index, V, ROOT, &left_out, &ids, &mut |n| {
                Ok(Now::Is(map[&n].clone()))
            })
            .unwrap();
            index.apply(V, c.changes);
            c.entered
        };
        let entered = run(vec![
            (31, file(30, "HEAD")),
            (30, folder(20, ".git")),
            (32, folder(20, "node_modules")),
            (33, file(32, "x.js")),
            (34, file(ROOT, "pagefile.sys")),
            (35, folder(ROOT, "Windows")),
            (36, folder(35, "Temp")),
            (37, file(36, "x.tmp")),
        ]);
        assert_eq!(entered, [30, 35]);
        assert_eq!(at(&index, r"docs\.git"), Some(30));
        for left_out in [31, 32, 33, 34, 36, 37] {
            assert_eq!(index.is_folder(V, left_out), None, "{left_out}");
        }
        // Another change of the same folder is none of its place.
        assert_eq!(run(vec![(30, folder(20, ".git"))]), []);
        // Under another name what it holds is listed, and the other way
        // round it is not any more.
        assert_eq!(run(vec![(30, folder(20, "git"))]), [30]);
        run(vec![(31, file(30, "HEAD"))]);
        assert_eq!(at(&index, r"docs\git\HEAD"), Some(31));
        assert_eq!(run(vec![(30, folder(20, ".git"))]), [30]);
        run(vec![(31, file(30, "HEAD"))]);
        assert_eq!(index.is_folder(V, 31), None);
        // A listed folder moved into a listed place goes with its files.
        run(vec![(24, folder(20, "node_modules"))]);
        assert_eq!(index.is_folder(V, 25), None);
    }

    #[test]
    fn a_record_that_cannot_be_read_keeps_its_entries() {
        let index = index();
        let all = LeftOut::default();
        let c = changes(&index, V, ROOT, &all, &[23, 21], &mut |_| Ok(Now::Damaged)).unwrap();
        assert_eq!(c.damaged, 2);
        assert!(c.changes.is_empty());
    }

    fn event(file: u64, parent: u64) -> Changed {
        Changed {
            file,
            parent,
            created: false,
            linked: false,
        }
    }

    fn made(file: u64, parent: u64) -> Changed {
        Changed {
            created: true,
            ..event(file, parent)
        }
    }

    /// An index of the folder with record number 20 alone, holding a.txt
    /// (21), in (22) with x (23), and a second name of 24.
    fn folder_index() -> Index {
        let index = Index::new();
        let info = VolumeInfo {
            id: V,
            root: r"G:\docs".into(),
            separator: '\\',
            label: "test".into(),
            root_key: 20,
        };
        index.add_volume(info).unwrap();
        index.set_lookup(V, true);
        index.replace(
            V,
            vec![
                entry(21, 20, "a.txt", false),
                entry(22, 20, "in", true),
                entry(23, 22, "x", false),
                entry(key(24, 1), 20, "link", false),
            ],
        );
        index
    }

    #[test]
    fn changes_elsewhere_on_the_drive_are_passed_over() {
        let index = folder_index();
        let read = |events: &[Changed]| to_read(&index, V, 20, events);
        let none = (vec![], HashSet::new());
        assert_eq!(read(&[event(90, ROOT), made(91, 90), made(92, 91)]), none);
        // The folder's own changes say nothing about what it holds.
        assert_eq!(read(&[event(20, ROOT)]), none);
        assert_eq!(read(&[event(21, 20)]).0, [21, 20]);
        assert_eq!(read(&[event(23, 22)]).0, [23, 22]);
        // Moved out, and a file changed through its name elsewhere.
        assert_eq!(read(&[event(22, 90)]).0, [22]);
        assert_eq!(read(&[event(24, 90)]).0, [24]);
        // A name may have been added inside, whatever folder is named.
        let linked = Changed {
            linked: true,
            ..event(95, 90)
        };
        assert_eq!(read(&[linked]).0, [95]);
        // Made inside a folder made in the same batch.
        let (numbers, new) = read(&[made(30, 20), made(31, 30)]);
        assert_eq!(numbers, [30, 20, 31, 30]);
        assert_eq!(new, HashSet::from([30, 31]));
        // Made elsewhere, filled there, then moved in: not made here, so
        // what it holds is looked up.
        let (numbers, new) = read(&[made(40, 90), made(41, 40), event(40, 90), event(40, 20)]);
        assert_eq!(numbers, [40, 20]);
        assert!(new.is_empty());
        // A whole drive passes nothing over.
        assert_eq!(to_read(&index, V, ROOT, &[event(90, 91)]).0, [90, 91]);
    }

    #[test]
    fn one_folder_is_kept_current() {
        let index = folder_index();
        let run = |now: Vec<(u64, Option<Record>)>| {
            let ids: Vec<u64> = now.iter().map(|(n, _)| *n).collect();
            let map: HashMap<u64, Option<Record>> = now.into_iter().collect();
            let skip = LeftOut::folders(&[vec!["skip".into()]]);
            let c = changes(&index, V, 20, &skip, &ids, &mut |n| {
                Ok(map[&n].clone().map_or(Now::Gone, Now::Is))
            })
            .unwrap();
            index.apply(V, c.changes);
            c.entered
        };
        let entered = run(vec![
            (20, Some(folder(ROOT, "docs"))),
            (30, Some(folder(20, "new"))),
            (31, Some(file(30, "n.txt"))),
            (32, Some(folder(20, "Skip"))),
            (33, Some(file(ROOT, "top.txt"))),
        ]);
        assert_eq!(entered, [30]);
        assert_eq!(at(&index, r"new\n.txt"), Some(31));
        assert_eq!(index.volume_stats(V).unwrap().0, 6);
        // Moved out with what it holds.
        run(vec![(22, Some(folder(90, "in")))]);
        assert_eq!(at(&index, "in"), None);
        assert_eq!(index.is_folder(V, 23), None);
    }

    #[test]
    fn the_way_to_a_folder_is_checked_name_by_name() {
        let map = HashMap::from([
            (20, folder(ROOT, "Users")),
            (21, folder(20, "Photos")),
            (22, file(ROOT, "f")),
        ]);
        let way = |names: &[&str], n: u64| {
            let names: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
            way_to(&names, n, &mut |n| {
                Ok(map.get(&n).cloned().map_or(Now::Gone, Now::Is))
            })
            .unwrap()
        };
        assert_eq!(way(&["users", "photos"], 21), Some(vec![21, 20]));
        assert_eq!(way(&["Photos"], 21), None, "a link to a folder elsewhere");
        assert_eq!(way(&["Link", "Photos"], 21), None);
        assert_eq!(way(&["Users", "Gone"], 40), None);
        assert_eq!(way(&["f"], 22), None);
        assert_eq!(way(&[], ROOT), Some(vec![]));
    }

    #[test]
    fn unnamed_names_are_counted_and_left_out() {
        let index = index();
        let mut r = file(20, "x");
        r.names[0].name = None;
        assert_eq!(run(&index, &[], vec![(70, Some(r))]), 1);
        assert_eq!(index.is_folder(V, 70), None);
    }
}

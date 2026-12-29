//! Turns change reports (paths) into index changes (keys).
//!
//! A path is turned into a key folder by folder through the index's
//! folder-and-name lookup. Entries added, renamed or removed earlier in the
//! same batch are not in the index yet, so the batch keeps its own notes of
//! them (`overlay`) and looks there first.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::atomic::{AtomicU64, Ordering};

use index_store::{Change, Index, NewEntry, VolumeId};

use crate::names::Reader;
use crate::scan::{Bounds, MAX_DEPTH, mount_point};
use crate::watch::Event;

pub(crate) enum Outcome {
    Changes(Vec<Change>),
    /// Reports were lost or cannot be placed: scan the drive again.
    Rescan,
    Failed(String),
}

/// A rename's old side: the key, whether it is a folder, and the old path
/// (as [`norm`] gives it).
pub(crate) type RenamedFrom = (u64, bool, String);

pub(crate) struct Updater<'a> {
    pub index: &'a Index,
    pub volume: VolumeId,
    pub root: &'a Path,
    /// The volume's top folder key.
    pub root_key: u64,
    pub keys: &'a AtomicU64,
    pub reader: &'a Reader,
    /// Where new folders are gone into: as read by the last full scan.
    pub bounds: std::sync::Arc<Bounds>,
    /// A rename's old side, waiting for its new side. Kept across batches,
    /// since the two may arrive apart.
    pub renamed_from: Option<RenamedFrom>,
    /// Skipped folders found while scanning new folders.
    pub skipped: u64,
    /// Skipped folders that can be read again.
    pub readable: u64,
    /// The folders the last full scan could not list, as [`norm`] gives
    /// their paths: a folder readable again counts down only if it was
    /// counted.
    pub scan_unread: &'a RefCell<HashSet<String>>,
    /// The reports were queued while a full scan ran. A folder renamed then
    /// may have been listed by the scan without its contents (it was gone
    /// when the scan went into it), so it is scanned again under its new
    /// name.
    pub fresh: bool,
    /// The drive could not be read while placing a report.
    pub unreadable: bool,
}

/// Per batch: path (as [`norm`] gives it) to key and whether it is a
/// folder; `None` for paths gone in this batch. Sorted, so the notes below
/// a folder are found together.
type Overlay = BTreeMap<String, Option<(u64, bool)>>;

/// The form paths are compared in: upper and lower case aside on Windows.
pub(crate) fn norm(rel: &str) -> String {
    if cfg!(windows) {
        rel.to_lowercase()
    } else {
        rel.to_owned()
    }
}

fn parts(rel: &str) -> Vec<&str> {
    rel.split(MAIN_SEPARATOR)
        .filter(|p| !p.is_empty())
        .collect()
}

fn joined(parts: &[&str]) -> String {
    parts.join(std::path::MAIN_SEPARATOR_STR)
}

/// Whether a name looks like a Windows short name (`LONGFO~1`,
/// `REPORT~12.PDF`): up to 6 characters without `~`, then `~` and digits,
/// then an optional extension of up to 3 characters. Short names hold no
/// lower-case letters.
fn short_name(name: &str) -> bool {
    if !cfg!(windows) || name.chars().any(char::is_lowercase) {
        return false;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (name, None),
    };
    let Some((head, digits)) = stem.split_once('~') else {
        return false;
    };
    (1..=6).contains(&head.chars().count())
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && ext.is_none_or(|e| e.chars().count() <= 3 && !e.contains('~'))
}

impl Updater<'_> {
    pub(crate) fn changes(&mut self, events: Vec<Event>) -> Outcome {
        let mut out = Vec::new();
        let mut overlay = Overlay::new();
        for ev in events {
            if !matches!(ev, Event::RenamedNew(_)) {
                self.flush_into(&mut out, &mut overlay);
            }
            match ev {
                Event::Overflow => return Outcome::Rescan,
                Event::Failed(e) => return Outcome::Failed(e),
                // A new folder the watch could not read. When it cannot be
                // read now either, the scan of the new folder (just before,
                // from its "added" report) already counted it; when it can,
                // only the watch missed it, and it is counted here. One too
                // deep was counted by the scan too.
                Event::Unwatched(p) => {
                    let counts = parts(&p).len() <= MAX_DEPTH && !self.excluded(&p);
                    if counts && self.reader.readable(&self.root.join(&p)) {
                        self.skipped += 1;
                    }
                }
                // Listed afresh with what it holds. What it holds that
                // cannot be read was counted by the full scan, or when it
                // appeared: not counted again each round.
                Event::Relist(p) => {
                    if !self.excluded(&p) {
                        let skipped = self.skipped;
                        self.relist(&mut out, &mut overlay, &p);
                        self.skipped = skipped;
                    }
                }
                Event::Readable(p) => {
                    if !self.excluded(&p) {
                        self.relist(&mut out, &mut overlay, &p);
                        // Reported while the full scan ran: counted only if
                        // the scan found it unreadable; reported after: it
                        // was counted, by that scan or when it appeared.
                        if !self.fresh || self.scan_unread.borrow_mut().remove(&norm(&p)) {
                            self.readable += 1;
                        }
                    }
                }
                Event::Added(p) | Event::Modified(p) => {
                    let p = self.expand(&p);
                    if !self.excluded(&p) {
                        let parts = parts(&p);
                        let existing = self.resolve(&overlay, &parts).map(|(k, _)| k);
                        self.upsert(&mut out, &mut overlay, &parts, existing);
                    }
                }
                Event::Removed(p) => {
                    if !self.excluded(&p) {
                        let parts = parts(&p);
                        if self.unplaceable(&overlay, &parts) {
                            return Outcome::Rescan;
                        }
                        self.remove(&mut out, &mut overlay, &parts);
                    }
                }
                Event::RenamedOld(p) => {
                    if self.excluded(&p) {
                        continue;
                    }
                    let parts = parts(&p);
                    if self.unplaceable(&overlay, &parts) {
                        return Outcome::Rescan;
                    }
                    if let Some((key, is_dir)) = self.resolve(&overlay, &parts) {
                        let old = norm(&joined(&parts));
                        // Notes below it move with it when the new side
                        // comes (or are dropped by `flush_into`).
                        overlay.insert(old.clone(), None);
                        self.renamed_from = Some((key, is_dir, old));
                    }
                }
                Event::RenamedNew(p) => {
                    let from = self.renamed_from.take();
                    let p = self.expand(&p);
                    if self.excluded(&p) {
                        // Moved into an excluded folder: gone from view.
                        if let Some((key, _, _)) = from {
                            out.push(Change::RemoveTree { key });
                        }
                        continue;
                    }
                    let parts = parts(&p);
                    let new = norm(&joined(&parts));
                    match from {
                        Some((key, was_dir, old)) => {
                            move_notes(&mut overlay, &old, &new);
                            // Another entry already at the new path is
                            // stale (a scan listed it while it moved, or the
                            // rename replaced it). Neither key can be
                            // trusted with what is inside: both go and the
                            // path is added afresh.
                            let there = self
                                .resolve(&overlay, &parts)
                                .map(|(k, _)| k)
                                .filter(|&k| k != key);
                            let afresh = was_dir && (self.fresh || self.stands_apart(&old, &new));
                            if there.is_some() || afresh {
                                out.push(Change::RemoveTree { key });
                                if let Some(k) = there {
                                    out.push(Change::RemoveTree { key: k });
                                }
                                forget(&mut overlay, &new);
                                self.upsert(&mut out, &mut overlay, &parts, None);
                            } else {
                                self.upsert(&mut out, &mut overlay, &parts, Some(key));
                            }
                        }
                        None => {
                            let existing = self.resolve(&overlay, &parts).map(|(k, _)| k);
                            self.upsert(&mut out, &mut overlay, &parts, existing);
                        }
                    }
                }
            }
            if self.unreadable {
                // Changes of this batch are dropped: placed against a
                // drive that is going, they would remove kept entries.
                return Outcome::Failed("the drive could not be read".to_owned());
            }
        }
        Outcome::Changes(out)
    }

    /// A rename whose new side never came: the entry left the drive (or an
    /// excluded folder took it). Called when other reports arrive, and by
    /// the indexer when reports go quiet.
    pub(crate) fn flush(&mut self) -> Vec<Change> {
        let mut out = Vec::new();
        self.flush_into(&mut out, &mut Overlay::new());
        out
    }

    fn flush_into(&mut self, out: &mut Vec<Change>, overlay: &mut Overlay) {
        if let Some((key, _, old)) = self.renamed_from.take() {
            out.push(Change::RemoveTree { key });
            forget(overlay, &old);
        }
    }

    fn excluded(&self, rel: &str) -> bool {
        self.reader.left_out.holds(self.root, &parts(rel))
    }

    /// Whether a folder moved from `old` to `new` holds what is left out at
    /// one of the two places and not at the other.
    fn stands_apart(&self, old: &str, new: &str) -> bool {
        let (old, new) = (parts(old), parts(new));
        let left_out = &self.reader.left_out;
        let ignored = &left_out.ignored;
        left_out.folder_below(self.root, &old)
            || left_out.folder_below(self.root, &new)
            || ignored.follow(old) != ignored.follow(new)
    }

    /// A reported path with its short names (`LONGFO~1`) made long, while
    /// it still exists. Reports may carry either form.
    fn expand(&self, rel: &str) -> String {
        let parts = parts(rel);
        if !parts.iter().any(|p| short_name(p)) {
            return rel.to_owned();
        }
        #[cfg(windows)]
        if let Some(long) = crate::sys::long_path(&self.root.join(rel)) {
            // The last parts are the reported ones; the root's own form is
            // left as it is.
            let names: Vec<String> = long
                .components()
                .rev()
                .take(parts.len())
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if names.len() == parts.len() {
                let names: Vec<&str> = names.iter().rev().map(String::as_str).collect();
                return joined(&names);
            }
        }
        rel.to_owned()
    }

    /// A path gone already, given with a short name the index does not
    /// know and no note of this batch explains: what it stood for cannot be
    /// worked out, so the drive is scanned again.
    fn unplaceable(&self, overlay: &Overlay, parts: &[&str]) -> bool {
        parts.iter().any(|p| short_name(p))
            && self.resolve(overlay, parts).is_none()
            && !(1..=parts.len()).any(|i| overlay.contains_key(&norm(&joined(&parts[..i]))))
    }

    /// The key at a path and whether it is a folder.
    fn resolve(&self, overlay: &Overlay, parts: &[&str]) -> Option<(u64, bool)> {
        let (mut key, mut is_dir) = (self.root_key, true);
        for i in 0..parts.len() {
            if let Some(note) = overlay.get(&norm(&joined(&parts[..=i]))) {
                (key, is_dir) = (*note)?;
                continue;
            }
            if !is_dir {
                return None;
            }
            key = self.index.find_child(self.volume, key, parts[i])?;
            is_dir = self.index.is_folder(self.volume, key)?;
        }
        Some((key, is_dir))
    }

    /// Lists the folder at `path` afresh with what it holds: the entry
    /// known so far goes with everything below it.
    fn relist(&mut self, out: &mut Vec<Change>, overlay: &mut Overlay, path: &str) {
        let parts = parts(path);
        if let Some((key, _)) = self.resolve(overlay, &parts) {
            out.push(Change::RemoveTree { key });
        }
        forget(overlay, &norm(path));
        self.upsert(out, overlay, &parts, None);
    }

    /// Adds or updates the entry at `parts` from what the drive shows now,
    /// under `key` if given. A folder new to the index is scanned with all
    /// it holds. Folders on the way that the index lacks are added first.
    fn upsert(
        &mut self,
        out: &mut Vec<Change>,
        overlay: &mut Overlay,
        parts: &[&str],
        mut key: Option<u64>,
    ) {
        let Some((&name, up)) = parts.split_last() else {
            return;
        };
        let rel = joined(parts);
        let full = self.root.join(&rel);
        // Where something is mounted is not looked at: its server may be
        // gone.
        let mounted = self.bounds.is_mount(&full);
        if mounted && key.is_some() {
            return;
        }
        let look = || self.reader.look(&full, &self.bounds);
        let seen = match (!mounted).then(look).transpose() {
            Ok(seen) => seen,
            // Gone already, while the drive is still there. An entry known
            // under this path goes too: its removal may be reported under
            // another name (a rename, then a removal of the new name), or
            // not at all.
            Err(_) if !self.reader.readable(self.root) => {
                // The drive itself cannot be read (pulled out, most
                // likely): nothing is changed, and the indexer stops.
                self.unreadable = true;
                return;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(key) = key {
                    out.push(Change::RemoveTree { key });
                }
                forget(overlay, &norm(&rel));
                return;
            }
            // There but not readable (access refused, a file waiting to
            // be deleted): left as it is; a later report tries again.
            Err(_) => return,
        };
        let parent = if up.is_empty() {
            self.root_key
        } else {
            match self.resolve(overlay, up) {
                Some((k, true)) => k,
                Some((_, false)) => return,
                None => {
                    self.upsert(out, overlay, up, None);
                    // Adding the folder scanned what it holds, this entry
                    // included: keep the key that scan gave it, or, for an
                    // entry known under another key (a rename into the new
                    // folder), drop the scan's copy.
                    let noted = self.resolve(overlay, parts).map(|(k, _)| k);
                    match (key, noted) {
                        (None, n) => key = n,
                        (Some(k), Some(n)) if n != k => {
                            out.push(Change::RemoveTree { key: n });
                            let stale: Vec<String> =
                                below(overlay, &norm(&joined(parts))).cloned().collect();
                            for p in stale {
                                overlay.remove(&p);
                            }
                        }
                        _ => {}
                    }
                    match self.resolve(overlay, up) {
                        Some((k, true)) => k,
                        _ => return,
                    }
                }
            }
        };
        let is_new = key.is_none();
        let key = key.unwrap_or_else(|| self.keys.fetch_add(1, Ordering::Relaxed));
        let entered = seen.as_ref().is_some_and(|seen| seen.entered);
        let e = match seen {
            Some(seen) => NewEntry {
                key,
                parent,
                name: name.to_owned(),
                ..seen.entry
            },
            None => mount_point(key, parent, name, true),
        };
        let is_dir = e.is_dir;
        out.push(Change::Upsert(e));
        overlay.insert(norm(&rel), Some((key, is_dir)));
        if is_dir && is_new && entered {
            self.add_contents(out, overlay, &full, &rel, key);
        }
    }

    /// Scans a folder new to the index and notes every path it holds.
    fn add_contents(
        &mut self,
        out: &mut Vec<Change>,
        overlay: &mut Overlay,
        full: &Path,
        rel: &str,
        key: u64,
    ) {
        let found = self.reader.list(full, key, self.keys, &self.bounds);
        if found.lost {
            self.unreadable = true;
            return;
        }
        self.skipped += found.skipped;
        let mut paths: HashMap<u64, String> = HashMap::new();
        paths.insert(key, rel.to_owned());
        let by_key: HashMap<u64, (u64, &str, bool)> = found
            .entries
            .iter()
            .map(|e| (e.key, (e.parent, e.name.as_str(), e.is_dir)))
            .collect();
        for e in &found.entries {
            // Walk up to a folder whose path is known, then back down.
            let mut chain = vec![e.key];
            let mut cur = e.parent;
            while !paths.contains_key(&cur) {
                chain.push(cur);
                cur = by_key[&cur].0;
            }
            for &k in chain.iter().rev() {
                let (parent, name, is_dir) = by_key[&k];
                let p = format!("{}{MAIN_SEPARATOR}{name}", paths[&parent]);
                overlay.insert(norm(&p), Some((k, is_dir)));
                paths.insert(k, p);
            }
        }
        out.extend(found.entries.into_iter().map(Change::Upsert));
    }

    fn remove(&mut self, out: &mut Vec<Change>, overlay: &mut Overlay, parts: &[&str]) {
        if let Some((key, _)) = self.resolve(overlay, parts) {
            out.push(Change::RemoveTree { key });
        }
        forget(overlay, &norm(&joined(parts)));
    }
}

/// The notes strictly below `path`.
fn below<'o>(overlay: &'o Overlay, path: &str) -> impl Iterator<Item = &'o String> {
    let prefix = format!("{path}{MAIN_SEPARATOR}");
    overlay
        .range(prefix.clone()..)
        .map(|(p, _)| p)
        .take_while(move |p| p.starts_with(&prefix))
}

/// Marks a path and everything noted below it as gone in this batch.
fn forget(overlay: &mut Overlay, path: &str) {
    let gone: Vec<String> = below(overlay, path).cloned().collect();
    for p in gone {
        overlay.insert(p, None);
    }
    overlay.insert(path.to_owned(), None);
}

/// Notes made below `old` in this batch now live below `new`, in place of
/// any notes left there by earlier removals.
fn move_notes(overlay: &mut Overlay, old: &str, new: &str) {
    let skip = old.len() + MAIN_SEPARATOR.len_utf8();
    let moved: Vec<(String, Option<(u64, bool)>)> = below(overlay, old)
        .filter_map(|p| {
            let note = overlay[p]?;
            Some((format!("{new}{MAIN_SEPARATOR}{}", &p[skip..]), Some(note)))
        })
        .collect();
    forget(overlay, old);
    let stale: Vec<String> = below(overlay, new).cloned().collect();
    for p in stale {
        overlay.remove(&p);
    }
    overlay.extend(moved);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_are_recognised() {
        let yes = ["LONGFO~1", "REPORT~12.PDF", "A~1.TXT", "PROGRA~1"];
        let no = [
            "~$report.docx",
            "~WRL0001.tmp",
            "file~",
            "a~b",
            "TOOLONGNA~1",
            "a~1.html",
        ];
        for n in yes {
            assert_eq!(short_name(n), cfg!(windows), "{n}");
        }
        for n in no {
            assert!(!short_name(n), "{n}");
        }
    }

    #[test]
    fn notes_move_and_are_forgotten() {
        let s = MAIN_SEPARATOR;
        let mut o = Overlay::new();
        o.insert(format!("a{s}x"), Some((1, false)));
        o.insert(format!("a{s}y"), None);
        o.insert(format!("ab{s}z"), Some((2, false)));
        o.insert(format!("b{s}x"), None);
        move_notes(&mut o, "a", "b");
        assert_eq!(o[&format!("b{s}x")], Some((1, false)));
        assert!(!o.contains_key(&format!("b{s}y")));
        assert_eq!(o[&format!("a{s}x")], None);
        assert_eq!(o[&format!("ab{s}z")], Some((2, false)));
        forget(&mut o, "b");
        assert_eq!(o[&format!("b{s}x")], None);
        assert_eq!(o["b"], None);
        assert_eq!(o[&format!("ab{s}z")], Some((2, false)));
    }
}

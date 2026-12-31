//! The rows of all paired computers as one table below the local results,
//! in an order of its own. Each computer gives its first rows in the order
//! asked for; here they are laid into one list.

use std::cmp::Ordering;
use std::collections::HashMap;

use core_protocol::message::{RequestId, ResultRow, Sort, SortKey};

use crate::columns::ending;
use crate::format::{count, plural};
use crate::rows::TallRows;
use crate::selection::Selection;

/// What the table is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// What the computers can sort by: they are asked again.
    Rows(SortKey),
    /// The computer's name: orders the rows that are there.
    Computer,
}

/// The sort each column stands for; see [`crate::columns::PEER_HEADINGS`].
pub const KEYS: [By; 7] = [
    By::Rows(SortKey::Name),
    By::Rows(SortKey::Extension),
    By::Rows(SortKey::Folder),
    By::Rows(SortKey::Size),
    By::Rows(SortKey::Modified),
    By::Rows(SortKey::Created),
    By::Computer,
];

/// One computer's answer.
#[derive(Debug)]
struct Part {
    machine: String,
    /// How many it found; it sends the first of them.
    total: u64,
    rows: Vec<ResultRow>,
    /// Of the search before, on screen until this search's answer.
    stale: bool,
}

/// A row, wherever it stands: the computer, the folder and the name.
type RowId = (String, String, String);

/// The selection of the rows before they changed.
#[derive(Debug, Default)]
struct Held {
    selected: Selection,
    ids: HashMap<u32, RowId>,
}

#[derive(Debug)]
pub struct PeerTable {
    /// The computers that gave rows, by name.
    parts: Vec<Part>,
    /// The table's rows: the part and the row in it.
    order: Vec<(u32, u32)>,
    by: By,
    descending: bool,
    /// The order the computers were asked for last.
    asked: Sort,
    /// The search the computers are asked for.
    pub(crate) query: Option<RequestId>,
    pub selection: Selection,
    /// Set while rows changed that `order` does not hold yet.
    held: Option<Held>,
    pub tall: TallRows,
}

impl Default for PeerTable {
    fn default() -> Self {
        Self {
            parts: Vec::new(),
            order: Vec::new(),
            by: By::Rows(SortKey::Relevance),
            descending: false,
            asked: Sort {
                key: SortKey::Relevance,
                descending: false,
            },
            query: None,
            selection: Selection::default(),
            held: None,
            tall: TallRows::default(),
        }
    }
}

impl PeerTable {
    /// How many rows there are.
    pub fn len(&self) -> u32 {
        self.order.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// A row and the computer it is on.
    pub fn get(&self, i: u32) -> Option<(&str, &ResultRow)> {
        let &(part, row) = self.order.get(i as usize)?;
        let part = self.parts.get(part as usize)?;
        Some((&part.machine, part.rows.get(row as usize)?))
    }

    /// The selected rows, in the table's order.
    pub fn selected(&self) -> Vec<(&str, &ResultRow)> {
        let places = self.selection.ranges().iter().cloned().flatten();
        places.filter_map(|i| self.get(i)).collect()
    }

    /// The line above the table: how many rows are shown of how many found.
    pub fn title(&self) -> String {
        let shown = self.order.len() as u64;
        let found: u64 = self.parts.iter().map(|p| p.total).sum();
        // A computer that says fewer than it sent is not believed.
        let found = plural(found.max(shown), "match", "matches");
        format!("Paired computers: Showing {} of {found}", count(shown))
    }

    pub fn by(&self) -> By {
        self.by
    }

    pub fn descending(&self) -> bool {
        self.descending
    }

    /// The order to ask the computers for.
    pub(crate) fn asks(&self) -> Sort {
        self.asked
    }

    /// Sorts the table another way: whether the computers are to be asked
    /// again.
    pub(crate) fn set_sort(&mut self, by: By, descending: bool) -> bool {
        self.by = by;
        self.descending = descending;
        self.changes();
        self.settle();
        let By::Rows(key) = by else {
            return false;
        };
        let asked = Sort { key, descending };
        std::mem::replace(&mut self.asked, asked) != asked
    }

    /// Another search was sent, `None` when nothing is searched for. The
    /// rows stay until a computer's new answer.
    pub(crate) fn begin(&mut self, query: Option<RequestId>) {
        self.query = query;
        for p in &mut self.parts {
            p.stale = true;
        }
        if query.is_none() {
            self.end();
            self.settle();
        }
    }

    /// A computer's answer to the search. One that found nothing is not
    /// shown.
    pub(crate) fn answer(&mut self, machine: String, total: u64, rows: Vec<ResultRow>) {
        self.changes();
        self.parts.retain(|p| p.machine != machine);
        if rows.is_empty() {
            return;
        }
        let name = machine.to_lowercase();
        let at = self
            .parts
            .partition_point(|p| (p.machine.to_lowercase(), &p.machine) < (name.clone(), &machine));
        let part = Part {
            machine,
            total,
            rows,
            stale: false,
        };
        self.parts.insert(at, part);
    }

    /// Every computer has answered or was given up: the rows of those that
    /// did not answer go.
    pub(crate) fn end(&mut self) {
        self.keep_parts(|p| !p.stale);
    }

    /// Only the computers `there` says are there stay.
    pub(crate) fn keep(&mut self, there: impl Fn(&str) -> bool) {
        self.keep_parts(|p| there(&p.machine));
    }

    fn keep_parts(&mut self, keep: impl Fn(&Part) -> bool) {
        if !self.parts.iter().all(&keep) {
            self.changes();
            self.parts.retain(keep);
        }
    }

    /// Called before the rows change: remembers what is selected.
    fn changes(&mut self) {
        if self.held.is_some() {
            return;
        }
        let selected = std::mem::take(&mut self.selection);
        let id = |i: u32| {
            let (machine, row) = self.get(i)?;
            Some((
                i,
                (machine.to_owned(), row.folder.clone(), row.name.clone()),
            ))
        };
        let places = selected.ranges().iter().cloned().flatten();
        let marks = [selected.focus(), selected.anchor()].into_iter().flatten();
        let ids = places.chain(marks).filter_map(id).collect();
        self.held = Some(Held { selected, ids });
    }

    /// Lays the changed rows into one list again. The rows selected stay
    /// selected wherever they are now; one that is gone is not.
    pub fn settle(&mut self) {
        let Some(held) = self.held.take() else {
            return;
        };
        self.order = self.ordered();
        let tall: Vec<bool> = (0..self.len())
            .map(|i| self.get(i).is_some_and(|(_, r)| r.line.is_some()))
            .collect();
        self.tall.clear();
        self.tall.arrived(0, &tall);
        if held.ids.is_empty() {
            return;
        }
        let now: HashMap<(&str, &str, &str), u32> = (0..self.len())
            .filter_map(|i| {
                let (machine, r) = self.get(i)?;
                Some(((machine, r.folder.as_str(), r.name.as_str()), i))
            })
            .collect();
        let selection = held.selected.moved(|i| {
            let (machine, folder, name) = held.ids.get(&i)?;
            now.get(&(machine, folder, name)).copied()
        });
        self.selection = selection;
    }

    fn ordered(&self) -> Vec<(u32, u32)> {
        struct Entry<'a> {
            at: (u32, u32),
            row: &'a ResultRow,
            name: String,
            folder: String,
        }
        let mut all: Vec<Entry> = Vec::new();
        for (p, part) in self.parts.iter().enumerate() {
            for (r, row) in part.rows.iter().enumerate() {
                all.push(Entry {
                    at: (p as u32, r as u32),
                    row,
                    name: row.name.to_lowercase(),
                    folder: row.folder.to_lowercase(),
                });
            }
        }
        let turned = |o: Ordering| if self.descending { o.reverse() } else { o };
        match self.by {
            // The parts are by name already, each in its computer's order.
            By::Computer => all.sort_by(|a, b| {
                let parts = turned(a.at.0.cmp(&b.at.0));
                parts.then(a.at.1.cmp(&b.at.1))
            }),
            // The first of each computer, then the second of each, and so
            // on: what fits best is first in each.
            By::Rows(SortKey::Relevance) => all.sort_by_key(|e| (e.at.1, e.at.0)),
            By::Rows(key) => all.sort_by(|a, b| {
                let by_key = match key {
                    SortKey::Folder => a.folder.cmp(&b.folder),
                    SortKey::Size => a.row.size.cmp(&b.row.size),
                    SortKey::Modified => a.row.modified.cmp(&b.row.modified),
                    SortKey::Created => a.row.created.cmp(&b.row.created),
                    SortKey::Extension => {
                        ending(&a.name, a.row.is_dir).cmp(ending(&b.name, b.row.is_dir))
                    }
                    _ => a.name.cmp(&b.name),
                };
                turned(by_key)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.folder.cmp(&b.folder))
                    .then(a.at.cmp(&b.at))
            }),
        }
        all.into_iter().map(|e| e.at).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_protocol::message::{RowOpen, Timestamp};

    fn row(name: &str, size: u64) -> ResultRow {
        ResultRow {
            name: name.into(),
            folder: "/data".into(),
            size,
            modified: Timestamp(-(size as i64)),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: RowOpen::Nothing,
            line: None,
        }
    }

    /// Two computers' answers to the search 1.
    fn two() -> PeerTable {
        let mut t = PeerTable::default();
        t.begin(Some(1));
        t.answer("nas".into(), 90, vec![row("b", 5), row("d", 1)]);
        t.answer("Desk".into(), 2, vec![row("c", 9), row("A", 3)]);
        t.end();
        t.settle();
        t
    }

    fn shown(t: &PeerTable) -> Vec<String> {
        (0..t.len())
            .map(|i| {
                let (machine, r) = t.get(i).unwrap();
                format!("{machine}:{}", r.name)
            })
            .collect()
    }

    #[test]
    fn the_rows_of_all_computers_are_one_list() {
        let t = two();
        // The computers' first rows, then their second ones.
        assert_eq!(shown(&t), ["Desk:c", "nas:b", "Desk:A", "nas:d"]);
        assert_eq!(t.title(), "Paired computers: Showing 4 of 92 matches");
    }

    #[test]
    fn a_sort_by_a_files_column_asks_again_and_one_by_computer_does_not() {
        let mut t = two();
        assert!(t.set_sort(KEYS[0], false));
        assert_eq!(t.asks().key, SortKey::Name);
        assert_eq!(shown(&t), ["Desk:A", "nas:b", "Desk:c", "nas:d"]);
        assert!(t.set_sort(KEYS[3], true));
        assert_eq!(shown(&t), ["Desk:c", "nas:b", "Desk:A", "nas:d"]);
        assert!(t.set_sort(KEYS[4], false));
        assert_eq!(shown(&t), ["Desk:c", "nas:b", "Desk:A", "nas:d"]);

        assert!(!t.set_sort(KEYS[6], false));
        assert_eq!(shown(&t), ["Desk:c", "Desk:A", "nas:b", "nas:d"]);
        assert!(!t.set_sort(KEYS[6], true));
        assert_eq!(shown(&t), ["nas:b", "nas:d", "Desk:c", "Desk:A"]);
        // The next search gives each computer's first rows in the order
        // asked for last.
        assert_eq!(t.asks().key, SortKey::Modified);
        assert!(!t.set_sort(KEYS[4], false), "in that order already");
    }

    #[test]
    fn types_and_creation_dates_are_sorted_across_the_computers() {
        let made = |name: &str, created: i64, is_dir: bool| ResultRow {
            created: Timestamp(created),
            is_dir,
            ..row(name, 1)
        };
        let mut t = PeerTable::default();
        t.begin(Some(1));
        t.answer(
            "a".into(),
            2,
            vec![made("x.txt", 3, false), made("y.PDF", 1, false)],
        );
        t.answer(
            "b".into(),
            2,
            vec![made("z.pdf", 2, false), made("old.zip", 4, true)],
        );
        t.end();
        t.settle();
        // Folders first, as the computers themselves sort them.
        t.set_sort(KEYS[1], false);
        assert_eq!(shown(&t), ["b:old.zip", "a:y.PDF", "b:z.pdf", "a:x.txt"]);
        t.set_sort(KEYS[5], false);
        assert_eq!(shown(&t), ["a:y.PDF", "b:z.pdf", "a:x.txt", "b:old.zip"]);
        t.set_sort(KEYS[5], true);
        assert_eq!(shown(&t), ["b:old.zip", "a:x.txt", "b:z.pdf", "a:y.PDF"]);
    }

    #[test]
    fn a_computer_that_finds_nothing_or_does_not_answer_is_not_shown() {
        let mut t = two();
        t.begin(Some(2));
        t.settle();
        assert_eq!(t.len(), 4, "until the new answers");
        t.answer("nas".into(), 0, Vec::new());
        t.settle();
        assert_eq!(shown(&t), ["Desk:c", "Desk:A"]);
        assert_eq!(t.title(), "Paired computers: Showing 2 of 2 matches");
        t.end();
        t.settle();
        assert!(t.is_empty());
        // One that was turned off, by the service's status.
        let mut t = two();
        t.keep(|m| m == "nas");
        t.settle();
        assert_eq!(shown(&t), ["nas:b", "nas:d"]);
        // Nothing searched for.
        t.begin(None);
        assert!(t.is_empty());
    }

    #[test]
    fn the_selected_rows_stay_selected_wherever_they_go() {
        let mut t = two();
        t.selection.click(1);
        t.selection.ctrl_click(2);
        let names = |t: &PeerTable| -> Vec<String> {
            t.selected().iter().map(|(_, r)| r.name.clone()).collect()
        };
        assert_eq!(names(&t), ["b", "A"]);
        t.set_sort(KEYS[0], false);
        assert_eq!(names(&t), ["A", "b"]);
        assert_eq!(t.selection.focus(), Some(0));
        // One of them is gone with the next answer; the same name on
        // another computer is another file.
        t.begin(Some(2));
        t.answer("nas".into(), 1, vec![row("A", 1)]);
        t.answer("Desk".into(), 1, vec![row("A", 3)]);
        t.end();
        t.settle();
        assert_eq!(t.selected().len(), 1);
        assert_eq!(t.selected()[0].0, "Desk");
        t.answer("Desk".into(), 1, vec![row("z", 3)]);
        t.settle();
        assert!(t.selection.is_empty() && t.selection.focus().is_none());
    }
}

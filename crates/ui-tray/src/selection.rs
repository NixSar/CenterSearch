//! The selected result rows: one row by a click, more with Ctrl-click and
//! Shift-click. Rows are kept by their place in the list, as ranges, so a
//! selection of many rows takes little room and needs no row loaded.

// A list holding one range is meant here: a selection of one stretch.
#![allow(clippy::single_range_in_vec_init)]

use core_protocol::message::ResultRow;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// The most rows one action works on.
pub const MAX_ACTION_ROWS: u64 = 100_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Sorted, apart and not touching.
    ranges: Vec<Range<u32>>,
    /// Where the last click was: Shift-click selects from here.
    anchor: Option<u32>,
    /// The row the keys move from and Enter opens.
    focus: Option<u32>,
}

impl Selection {
    /// A click: this row alone.
    pub fn click(&mut self, i: u32) {
        self.ranges = vec![i..i + 1];
        self.anchor = Some(i);
        self.focus = Some(i);
    }

    /// Ctrl-click: the row is added, or taken out when it was selected.
    /// Taken out, the next selected row has the keys, else the one before.
    pub fn ctrl_click(&mut self, i: u32) {
        if self.contains(i) {
            self.remove(i);
            let next = self.ranges.iter().find(|r| r.start > i).map(|r| r.start);
            let before = self.ranges.iter().rev().find(|r| r.end <= i);
            self.focus = next.or(before.map(|r| r.end - 1));
        } else {
            self.add(i..i + 1);
            self.focus = Some(i);
        }
        self.anchor = Some(i);
    }

    /// Shift-click: every row from the last clicked one to this one, and
    /// no other. With no click before, as a click.
    pub fn shift_click(&mut self, i: u32) {
        let Some(a) = self.anchor else {
            self.click(i);
            return;
        };
        self.ranges = vec![a.min(i)..a.max(i) + 1];
        self.focus = Some(i);
    }

    /// Right-click: a row not selected is selected alone; on a selected
    /// row the selection stays.
    pub fn right_click(&mut self, i: u32) {
        if !self.contains(i) {
            self.click(i);
        }
    }

    /// The keys moved to this row (or to none): it alone is selected.
    pub fn set_focus(&mut self, i: Option<u32>) {
        match i {
            Some(i) => self.click(i),
            None => self.clear(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn contains(&self, i: u32) -> bool {
        self.ranges.iter().any(|r| r.contains(&i))
    }

    pub fn count(&self) -> u64 {
        self.ranges.iter().map(|r| u64::from(r.end - r.start)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn focus(&self) -> Option<u32> {
        self.focus
    }

    /// Where the last click was.
    pub fn anchor(&self) -> Option<u32> {
        self.anchor
    }

    /// The same rows after they moved: `to` gives each one's place now,
    /// `None` for one that is gone.
    pub fn moved(&self, to: impl Fn(u32) -> Option<u32>) -> Self {
        let mut now = Self {
            ranges: Vec::new(),
            anchor: self.anchor.and_then(&to),
            focus: self.focus.and_then(&to),
        };
        let places = self.ranges.iter().cloned().flatten();
        let mut places: Vec<u32> = places.filter_map(&to).collect();
        places.sort_unstable();
        for i in places {
            match now.ranges.last_mut() {
                Some(last) if last.end == i => last.end += 1,
                _ => now.ranges.push(i..i + 1),
            }
        }
        now
    }

    /// The selected row when exactly one is selected.
    pub fn single(&self) -> Option<u32> {
        match self.ranges.as_slice() {
            [r] if r.end - r.start == 1 => Some(r.start),
            _ => None,
        }
    }

    /// The selected places, in list order.
    pub fn ranges(&self) -> &[Range<u32>] {
        &self.ranges
    }

    fn add(&mut self, new: Range<u32>) {
        self.ranges.push(new);
        self.ranges.sort_by_key(|r| r.start);
        let mut merged: Vec<Range<u32>> = Vec::with_capacity(self.ranges.len());
        for r in self.ranges.drain(..) {
            match merged.last_mut() {
                Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                _ => merged.push(r),
            }
        }
        self.ranges = merged;
    }

    fn remove(&mut self, i: u32) {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        for r in self.ranges.drain(..) {
            if r.contains(&i) {
                if r.start < i {
                    out.push(r.start..i);
                }
                if i + 1 < r.end {
                    out.push(i + 1..r.end);
                }
            } else {
                out.push(r);
            }
        }
        self.ranges = out;
    }
}

/// The file of a row: its folder and name.
pub fn file_of(row: &ResultRow) -> PathBuf {
    Path::new(&row.folder).join(&row.name)
}

/// Keeps the selection on its file when the rows are replaced: a selection
/// of one row stays when the same file is at that place again; any other
/// goes.
#[derive(Debug, Default)]
pub struct Follow {
    /// The generation of the rows the selection was made on.
    seen: u64,
    /// The selected place and the file that was there, until that row
    /// arrives again.
    checking: Option<(u32, PathBuf)>,
}

impl Follow {
    /// Another selection was made: nothing is left to check.
    pub fn forget(&mut self) {
        self.checking = None;
    }

    /// The selected file, asked before the service's answers are taken in:
    /// from its row, or, while that row has not arrived again after an
    /// earlier refresh, the one being checked.
    pub fn selected<'a>(
        &self,
        selection: &Selection,
        row: impl Fn(u32) -> Option<&'a ResultRow>,
    ) -> Option<PathBuf> {
        let i = selection.single()?;
        row(i)
            .map(file_of)
            .or_else(|| self.checking.as_ref().map(|(_, file)| file.clone()))
    }

    /// Called once the answers are in, with what [`Self::selected`] gave
    /// before them. `beyond` tells whether a place is known to be past the
    /// end of the list. `true` when the selection was dropped.
    pub fn check<'a>(
        &mut self,
        selection: &mut Selection,
        was: Option<PathBuf>,
        generation: u64,
        row: impl Fn(u32) -> Option<&'a ResultRow>,
        beyond: impl Fn(u32) -> bool,
    ) -> bool {
        if generation != self.seen {
            self.seen = generation;
            self.checking = selection.single().zip(was);
            if self.checking.is_none() {
                return drop_all(selection);
            }
        }
        let Some((i, file)) = &self.checking else {
            return false;
        };
        let lost = match row(*i) {
            Some(r) => file_of(r) != *file,
            None if beyond(*i) => true,
            None => return false,
        };
        self.checking = None;
        lost && drop_all(selection)
    }
}

/// Clears the selection; `false` when there was none.
fn drop_all(selection: &mut Selection) -> bool {
    let had = !selection.is_empty();
    selection.clear();
    had
}

/// The file clicked last: a double click opens a file only when both of
/// its clicks were on that file, also when the rows moved between them.
#[derive(Debug, Default)]
pub struct Clicks(Option<PathBuf>);

impl Clicks {
    /// A click on this file; `true` when the one before was on it too.
    pub fn again(&mut self, row: &ResultRow) -> bool {
        let file = file_of(row);
        let again = self.0.as_ref() == Some(&file);
        self.0 = Some(file);
        again
    }
}

/// The rows an action that needs the files uses: those on connected
/// drives whose path is whole (not cut).
pub fn usable(rows: &[ResultRow]) -> Vec<&ResultRow> {
    rows.iter().filter(|r| !r.offline && !r.cut).collect()
}

/// What a menu entry adds when it uses fewer rows than are selected
/// ("3 of 5 selected items"); nothing when it uses them all.
pub fn of_text(used: usize, selected: usize) -> Option<String> {
    (used != selected).then(|| format!("{used} of {selected} selected items"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_protocol::message::{RowOpen, Timestamp};

    fn picked(s: &Selection) -> Vec<u32> {
        s.ranges().iter().flat_map(|r| r.clone()).collect()
    }

    #[test]
    fn click_selects_one_row() {
        let mut s = Selection::default();
        s.click(4);
        s.click(7);
        assert_eq!(picked(&s), [7]);
        assert_eq!(s.single(), Some(7));
        assert_eq!(s.focus(), Some(7));
    }

    #[test]
    fn ctrl_click_adds_and_takes_out() {
        let mut s = Selection::default();
        s.click(2);
        s.ctrl_click(5);
        s.ctrl_click(3);
        s.ctrl_click(4);
        assert_eq!(s.ranges(), [2..6]);
        s.ctrl_click(4);
        assert_eq!(picked(&s), [2, 3, 5]);
        assert_eq!(s.count(), 3);
        assert_eq!(s.single(), None);
        s.ctrl_click(2);
        s.ctrl_click(3);
        s.ctrl_click(5);
        assert!(s.is_empty());
    }

    #[test]
    fn a_row_taken_out_does_not_keep_the_keys() {
        let mut s = Selection::default();
        s.click(2);
        s.ctrl_click(5);
        s.ctrl_click(8);
        s.ctrl_click(5);
        assert_eq!(s.focus(), Some(8), "the next one selected");
        s.ctrl_click(8);
        assert_eq!(s.focus(), Some(2), "none after it: the one before");
        s.ctrl_click(2);
        assert_eq!(s.focus(), None);
    }

    /// What the window does each frame, for a list of rows.
    fn frame(
        f: &mut Follow,
        s: &mut Selection,
        generation: u64,
        before: &[ResultRow],
        after: &[ResultRow],
        whole: bool,
    ) -> bool {
        let was = f.selected(s, |i| before.get(i as usize));
        f.check(
            s,
            was,
            generation,
            |i| after.get(i as usize),
            |i| whole && i as usize >= after.len(),
        )
    }

    #[test]
    fn the_selection_goes_when_other_rows_take_its_place() {
        let (a, b) = (row("a", false, false), row("b", false, false));
        let (ab, ba) = ([a.clone(), b.clone()], [b.clone(), a.clone()]);
        let mut f = Follow::default();
        let mut s = Selection::default();
        s.click(0);
        // The same file at its place: it stays.
        assert!(!frame(&mut f, &mut s, 1, &ab, &ab, true));
        assert_eq!(s.single(), Some(0));
        // Another one there, once its row has arrived.
        assert!(!frame(&mut f, &mut s, 2, &ab, &[], false));
        assert_eq!(s.single(), Some(0));
        assert!(frame(&mut f, &mut s, 2, &[], &ba, true));
        assert!(s.is_empty());
        // The list ends before it.
        s.click(1);
        assert!(frame(&mut f, &mut s, 3, &ab, &ab[..1], true));
        // Several selected.
        s.click(0);
        s.shift_click(1);
        assert!(frame(&mut f, &mut s, 4, &ab, &ab, true));
    }

    /// A click on a column heading replaces the rows while the window is
    /// drawn, after that frame's check: the next frame's sees it.
    #[test]
    fn the_selection_goes_when_the_rows_went_after_the_check() {
        let ab = [row("a", false, false), row("b", false, false)];
        let mut f = Follow::default();
        let mut s = Selection::default();
        s.click(1);
        assert!(!frame(&mut f, &mut s, 0, &ab, &ab, true));
        assert!(frame(&mut f, &mut s, 1, &[], &ab, true));
        assert!(s.is_empty());
    }

    #[test]
    fn a_double_click_is_two_clicks_on_one_file() {
        let (a, b) = (row("a", false, false), row("b", false, false));
        let mut c = Clicks::default();
        assert!(!c.again(&a));
        assert!(c.again(&a));
        assert!(!c.again(&b), "the rows moved between the clicks");
        assert!(c.again(&b));
    }

    #[test]
    fn shift_click_selects_from_the_last_click() {
        let mut s = Selection::default();
        s.click(10);
        s.shift_click(13);
        assert_eq!(picked(&s), [10, 11, 12, 13]);
        // Upward from the same place, the earlier range replaced.
        s.shift_click(8);
        assert_eq!(picked(&s), [8, 9, 10]);
        assert_eq!(s.focus(), Some(8));
        // After a Ctrl-click, from there.
        s.ctrl_click(20);
        s.shift_click(22);
        assert_eq!(picked(&s), [20, 21, 22]);
        // With no click before, as a click.
        let mut s = Selection::default();
        s.shift_click(3);
        assert_eq!(picked(&s), [3]);
    }

    #[test]
    fn a_large_range_takes_no_room() {
        let mut s = Selection::default();
        s.click(0);
        s.shift_click(999_999);
        assert_eq!(s.count(), 1_000_000);
        assert_eq!(s.ranges().len(), 1);
    }

    #[test]
    fn right_click_keeps_a_selection_it_is_in() {
        let mut s = Selection::default();
        s.click(1);
        s.shift_click(3);
        s.right_click(2);
        assert_eq!(picked(&s), [1, 2, 3]);
        s.right_click(9);
        assert_eq!(picked(&s), [9]);
    }

    #[test]
    fn keys_select_one_row_or_none() {
        let mut s = Selection::default();
        s.click(1);
        s.shift_click(5);
        s.set_focus(Some(6));
        assert_eq!(picked(&s), [6]);
        s.set_focus(None);
        assert!(s.is_empty());
        assert_eq!(s.focus(), None);
    }

    fn row(name: &str, offline: bool, cut: bool) -> ResultRow {
        ResultRow {
            name: name.into(),
            folder: "/data".into(),
            size: 0,
            modified: Timestamp(0),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut,
            offline,
            open: RowOpen::Own,
            line: None,
        }
    }

    #[test]
    fn actions_use_connected_whole_rows() {
        let rows = vec![
            row("a", false, false),
            row("b", true, false),
            row("c", false, true),
            row("d", false, false),
        ];
        let used: Vec<&str> = usable(&rows).iter().map(|r| r.name.as_str()).collect();
        assert_eq!(used, ["a", "d"]);
        assert_eq!(of_text(2, 4).as_deref(), Some("2 of 4 selected items"));
        assert_eq!(of_text(4, 4), None);
    }
}

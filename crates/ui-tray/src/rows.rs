//! Where each row of the results stands. A row is one line high; a file
//! found by its text has the matching line under its name and is two.

use std::ops::Range;

/// The rows known to be two lines high, in order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TallRows(Vec<u32>);

impl TallRows {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Rows that arrived, from `first` on: whether each is two lines high.
    /// They take the place of what was known of these rows.
    pub fn arrived(&mut self, first: u32, tall: &[bool]) {
        let end = first.saturating_add(u32::try_from(tall.len()).unwrap_or(u32::MAX));
        let new = (first..end).zip(tall).filter(|(_, t)| **t).map(|(i, _)| i);
        let known = self.before(first)..self.before(end);
        self.0.splice(known, new);
    }

    /// How many rows above `row` are two lines high.
    fn before(&self, row: u32) -> usize {
        self.0.partition_point(|r| *r < row)
    }
}

/// The places of all rows, counted from the top of the first one.
#[derive(Clone, Copy)]
pub struct Places<'a> {
    tall: &'a TallRows,
    total: u32,
    /// A row of one line, with the space under it.
    step: f64,
    /// What a second line adds.
    line: f64,
}

impl<'a> Places<'a> {
    pub fn new(tall: &'a TallRows, total: u32, step: f32, line: f32) -> Self {
        Self {
            tall,
            total,
            step: f64::from(step),
            line: f64::from(line),
        }
    }

    /// The top of `row`; of the row after the last one, the end of the list.
    pub fn top(&self, row: u32) -> f64 {
        let row = row.min(self.total);
        f64::from(row) * self.step + self.tall.before(row) as f64 * self.line
    }

    /// The height of `row` with the space under it.
    pub fn height(&self, row: u32) -> f32 {
        (self.top(row + 1) - self.top(row)) as f32
    }

    /// The row at `y`.
    pub fn at(&self, y: f64) -> u32 {
        let (mut low, mut high) = (0, self.total.saturating_sub(1));
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            if self.top(middle) <= y {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        low
    }

    /// The rows seen between `top` and `bottom`, those cut off included.
    pub fn seen(&self, top: f32, bottom: f32) -> Range<u32> {
        let first = self.at(f64::from(top));
        let end = self.at(f64::from(bottom)).saturating_add(1);
        first..end.min(self.total)
    }

    /// The scroll offset that brings `row` fully into view, or `None` when
    /// it already is. `top`: the current offset; `height`: the visible
    /// height.
    pub fn scroll_to(&self, row: u32, top: f32, height: f32) -> Option<f32> {
        let (from, to) = (self.top(row) as f32, self.top(row + 1) as f32);
        if from < top {
            Some(from)
        } else if to > top + height {
            Some((to - height).max(0.0))
        } else {
            None
        }
    }

    /// How many rows fit on the screen at this offset; at least one.
    pub fn page(&self, top: f32, height: f32) -> u32 {
        let seen = self.seen(top, top + height);
        (seen.end - seen.start).saturating_sub(1).max(1)
    }
}

/// The row at the top of the view and how far it is scrolled out. It stays
/// there when rows above it turn out to be higher.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Anchor {
    row: u32,
    out: f64,
}

impl Anchor {
    pub fn new(places: &Places, offset: f32) -> Self {
        let offset = f64::from(offset);
        let row = places.at(offset);
        Self {
            row,
            out: offset - places.top(row),
        }
    }

    /// The offset that keeps the row in place, or `None` while `offset`
    /// does.
    pub fn moved(&self, places: &Places, offset: f32) -> Option<f32> {
        let kept = (places.top(self.row) + self.out) as f32;
        ((kept - offset).abs() > 0.5).then_some(kept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 rows of 20, of which 2, 3 and 7 are 18 higher.
    fn tall() -> TallRows {
        let mut tall = TallRows::default();
        tall.arrived(0, &[false, false, true, true, false]);
        tall.arrived(5, &[false, false, true, false, false]);
        tall
    }

    #[test]
    fn only_a_row_with_a_matching_line_is_two_lines_high() {
        let tall = tall();
        let p = Places::new(&tall, 10, 20.0, 18.0);
        let heights: Vec<f32> = (0..10).map(|i| p.height(i)).collect();
        let (one, two) = (20.0, 38.0);
        assert_eq!(heights, [one, one, two, two, one, one, one, two, one, one]);
        assert_eq!(p.top(3), 78.0);
        assert_eq!(p.top(10), 254.0);
    }

    #[test]
    fn rows_that_arrive_again_take_the_place_of_the_old_ones() {
        let mut tall = tall();
        tall.arrived(0, &[true, false, false, false, false]);
        assert_eq!(tall.0, [0, 7]);
        tall.clear();
        assert_eq!(tall, TallRows::default());
    }

    #[test]
    fn a_place_belongs_to_the_row_that_is_drawn_there() {
        let tall = tall();
        let p = Places::new(&tall, 10, 20.0, 18.0);
        for row in 0..10 {
            assert_eq!(p.at(p.top(row)), row);
            assert_eq!(p.at(p.top(row + 1) - 0.5), row);
        }
        assert_eq!(p.at(-5.0), 0);
        assert_eq!(p.at(9999.0), 9);
        assert_eq!(p.seen(45.0, 120.0), 2..5);
        assert_eq!(p.seen(0.0, 9999.0), 0..10);
        assert_eq!(Places::new(&tall, 0, 20.0, 18.0).seen(0.0, 100.0), 0..0);
    }

    #[test]
    fn scrolling_brings_the_whole_row_into_view() {
        let tall = tall();
        let p = Places::new(&tall, 10, 20.0, 18.0);
        // From 40 to 116: rows 2 and 3.
        assert_eq!(p.scroll_to(3, 40.0, 76.0), None);
        assert_eq!(p.scroll_to(1, 40.0, 76.0), Some(20.0));
        assert_eq!(p.scroll_to(4, 40.0, 76.0), Some(60.0));
        assert_eq!(p.scroll_to(7, 40.0, 76.0), Some(138.0));
        assert_eq!(p.page(40.0, 80.0), 2);
        assert_eq!(p.page(0.0, 5.0), 1);
    }

    #[test]
    fn the_top_row_stays_when_a_row_above_it_grows() {
        let mut tall = TallRows::default();
        let anchor = Anchor::new(&Places::new(&tall, 100, 20.0, 18.0), 405.0);
        assert_eq!(
            anchor.moved(&Places::new(&tall, 100, 20.0, 18.0), 405.0),
            None
        );
        tall.arrived(0, &[true; 10]);
        let p = Places::new(&tall, 100, 20.0, 18.0);
        assert_eq!(anchor.moved(&p, 405.0), Some(585.0));
        // One below it, or it itself, moves nothing.
        tall.arrived(0, &[false; 10]);
        tall.arrived(20, &[true; 10]);
        assert_eq!(
            anchor.moved(&Places::new(&tall, 100, 20.0, 18.0), 405.0),
            None
        );
    }

    #[test]
    fn a_million_rows_are_found_at_once() {
        let mut tall = TallRows::default();
        tall.arrived(0, &vec![true; 1_000_000]);
        let p = Places::new(&tall, 1_000_000, 20.0, 18.0);
        let start = std::time::Instant::now();
        for row in (0..1_000_000).step_by(1000) {
            assert_eq!(p.at(p.top(row)), row);
        }
        assert!(start.elapsed().as_millis() < 500);
    }
}

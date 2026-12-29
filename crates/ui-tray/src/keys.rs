//! Moving the selected row with the keyboard, and keeping it in view.

/// A key that moves the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The row selected after `m`, starting from `selected`, in a list of
/// `total` rows with `page` rows to a screen. With no row selected, End
/// goes to the last row and every other key to the first. An empty list
/// has no selection.
pub fn moved(selected: Option<u32>, m: Move, total: u32, page: u32) -> Option<u32> {
    if total == 0 {
        return None;
    }
    let last = total - 1;
    let page = page.max(1);
    let Some(i) = selected.map(|i| i.min(last)) else {
        return Some(if m == Move::End { last } else { 0 });
    };
    Some(match m {
        Move::Up => i.saturating_sub(1),
        Move::Down => i.saturating_add(1).min(last),
        Move::PageUp => i.saturating_sub(page),
        Move::PageDown => i.saturating_add(page).min(last),
        Move::Home => 0,
        Move::End => last,
    })
}

/// Rows that fit in `height`, each `step` high; at least one.
pub fn page_rows(height: f32, step: f32) -> u32 {
    if step <= 0.0 || !height.is_finite() {
        return 1;
    }
    ((height / step).floor() as u32).max(1)
}

/// The scroll offset that brings `row` fully into view, or `None` when it
/// already is. `step`: one row's height with its spacing; `top`: the
/// current offset; `height`: the visible height.
pub fn scroll_to(row: u32, step: f32, top: f32, height: f32) -> Option<f32> {
    let y = row as f32 * step;
    if y < top {
        Some(y)
    } else if y + step > top + height {
        Some((y + step - height).max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_within_the_list() {
        assert_eq!(moved(Some(5), Move::Up, 10, 3), Some(4));
        assert_eq!(moved(Some(5), Move::Down, 10, 3), Some(6));
        assert_eq!(moved(Some(5), Move::PageUp, 10, 3), Some(2));
        assert_eq!(moved(Some(5), Move::PageDown, 10, 3), Some(8));
        assert_eq!(moved(Some(5), Move::Home, 10, 3), Some(0));
        assert_eq!(moved(Some(5), Move::End, 10, 3), Some(9));
    }

    #[test]
    fn moving_stops_at_the_ends() {
        assert_eq!(moved(Some(0), Move::Up, 10, 3), Some(0));
        assert_eq!(moved(Some(1), Move::PageUp, 10, 3), Some(0));
        assert_eq!(moved(Some(9), Move::Down, 10, 3), Some(9));
        assert_eq!(moved(Some(8), Move::PageDown, 10, 3), Some(9));
        assert_eq!(
            moved(Some(u32::MAX - 1), Move::PageDown, u32::MAX, 3),
            Some(u32::MAX - 1)
        );
    }

    #[test]
    fn no_selection_and_no_rows() {
        assert_eq!(moved(None, Move::Down, 10, 3), Some(0));
        assert_eq!(moved(None, Move::Up, 10, 3), Some(0));
        assert_eq!(moved(None, Move::End, 10, 3), Some(9));
        assert_eq!(moved(None, Move::Down, 0, 3), None);
        assert_eq!(moved(Some(4), Move::Down, 0, 3), None);
        // A selection past a list that shrank is brought back inside it.
        assert_eq!(moved(Some(40), Move::Up, 10, 3), Some(8));
        // A page of no rows still moves one.
        assert_eq!(moved(Some(5), Move::PageDown, 10, 0), Some(6));
    }

    #[test]
    fn rows_per_page() {
        assert_eq!(page_rows(100.0, 20.0), 5);
        assert_eq!(page_rows(119.0, 20.0), 5);
        assert_eq!(page_rows(5.0, 20.0), 1);
        assert_eq!(page_rows(100.0, 0.0), 1);
        assert_eq!(page_rows(f32::NAN, 20.0), 1);
    }

    #[test]
    fn scrolling_brings_the_row_into_view() {
        // Rows of 20, view 100 high at offset 200 shows rows 10 to 14.
        assert_eq!(scroll_to(12, 20.0, 200.0, 100.0), None);
        assert_eq!(scroll_to(10, 20.0, 200.0, 100.0), None);
        assert_eq!(scroll_to(14, 20.0, 200.0, 100.0), None);
        assert_eq!(scroll_to(9, 20.0, 200.0, 100.0), Some(180.0));
        assert_eq!(scroll_to(15, 20.0, 200.0, 100.0), Some(220.0));
        assert_eq!(scroll_to(0, 20.0, 50.0, 100.0), Some(0.0));
    }
}

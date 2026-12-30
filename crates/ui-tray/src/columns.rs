//! The result columns: their headings, the sort each one stands for, and
//! their widths as shares of the row.

use core_protocol::message::{Sort, SortKey};

pub const HEADINGS: [&str; 4] = ["Name", "Path", "Size", "Date modified"];
/// The sort each column stands for.
pub const KEYS: [SortKey; 4] = [
    SortKey::Name,
    SortKey::Folder,
    SortKey::Size,
    SortKey::Modified,
];
/// Widths when nothing is saved.
pub const DEFAULT: [f32; 4] = [0.32, 0.40, 0.12, 0.16];
/// The columns of the paired computers' table; their sorts are
/// [`crate::peer_table::KEYS`].
pub const PEER_HEADINGS: [&str; 5] = ["Name", "Path", "Size", "Date modified", "Computer"];
pub const PEER_DEFAULT: [f32; 5] = [0.28, 0.32, 0.10, 0.15, 0.15];
/// The narrowest a column may be dragged.
pub const MIN: f32 = 0.05;

/// The sort after a click on the heading of `key`: the same column again
/// reverses the order, another column sorts by it from the start.
pub fn next_sort(current: Sort, key: SortKey) -> Sort {
    if current.key == key {
        Sort {
            key,
            descending: !current.descending,
        }
    } else {
        Sort {
            key,
            descending: false,
        }
    }
}

/// The widths after the edge between column `edge` and the next one moved
/// by `delta` (a share of the row). Neither column gets narrower than
/// [`MIN`]; the others keep their widths.
pub fn resize<const N: usize>(widths: [f32; N], edge: usize, delta: f32) -> [f32; N] {
    let mut w = widths;
    if edge + 1 >= w.len() || !delta.is_finite() {
        return w;
    }
    let low = MIN - w[edge];
    let high = w[edge + 1] - MIN;
    if low > high {
        return w;
    }
    let d = delta.clamp(low, high);
    w[edge] += d;
    w[edge + 1] -= d;
    w
}

/// Whether saved widths can be used: each at least [`MIN`], together the
/// whole row.
pub fn valid(widths: &[f32]) -> bool {
    widths.iter().all(|w| w.is_finite() && *w >= MIN - 1e-4)
        && (widths.iter().sum::<f32>() - 1.0).abs() < 0.01
}

/// Where the columns start and end in a row `width` wide, from its left.
pub fn edges(widths: &[f32], width: f32) -> Vec<f32> {
    let mut e = vec![0.0];
    let mut at = 0.0;
    for w in widths {
        at += w * width;
        e.push(at);
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by(key: SortKey, descending: bool) -> Sort {
        Sort { key, descending }
    }

    #[test]
    fn clicking_headings() {
        let start = by(SortKey::Relevance, false);
        let name = next_sort(start, SortKey::Name);
        assert_eq!(name, by(SortKey::Name, false));
        let name_down = next_sort(name, SortKey::Name);
        assert_eq!(name_down, by(SortKey::Name, true));
        assert_eq!(
            next_sort(name_down, SortKey::Name),
            by(SortKey::Name, false)
        );
        assert_eq!(
            next_sort(name_down, SortKey::Size),
            by(SortKey::Size, false)
        );
    }

    #[test]
    fn dragging_an_edge() {
        let w = resize(DEFAULT, 0, 0.1);
        assert!((w[0] - 0.42).abs() < 1e-6 && (w[1] - 0.30).abs() < 1e-6);
        assert_eq!(&w[2..], &DEFAULT[2..]);
        assert!(valid(&w));
        // No column gets narrower than MIN, whichever way.
        let w = resize(DEFAULT, 2, 1.0);
        assert!((w[3] - MIN).abs() < 1e-6);
        let w = resize(DEFAULT, 2, -1.0);
        assert!((w[2] - MIN).abs() < 1e-6);
        assert!(valid(&w));
        // No edge after the last column; bad input changes nothing.
        assert_eq!(resize(DEFAULT, 3, 0.1), DEFAULT);
        assert_eq!(resize(DEFAULT, 0, f32::NAN), DEFAULT);
    }

    #[test]
    fn saved_widths_checked() {
        assert!(valid(&DEFAULT) && valid(&PEER_DEFAULT));
        assert!(valid(&resize(PEER_DEFAULT, 3, 0.02)));
        assert!(!valid(&[0.5, 0.5, 0.5, 0.5]));
        assert!(!valid(&[0.97, 0.01, 0.01, 0.01]));
        assert!(!valid(&[f32::NAN, 0.4, 0.3, 0.3]));
    }

    #[test]
    fn column_edges() {
        let e = edges(&DEFAULT, 1000.0);
        assert_eq!(e[0], 0.0);
        assert!((e[1] - 320.0).abs() < 1e-3);
        assert!((e[4] - 1000.0).abs() < 1e-3);
    }
}

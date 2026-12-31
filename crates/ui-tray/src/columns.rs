//! The result columns: their headings, the sort each one stands for, and
//! their widths as shares of the row.

use core_protocol::message::{Sort, SortKey};
use serde::{Deserialize, Deserializer};

/// The widths of the local results' columns.
pub type Widths = [f32; 6];
/// The widths of the paired computers' columns.
pub type PeerWidths = [f32; 7];

pub const HEADINGS: [&str; 6] = [
    "Name",
    "Type",
    "Path",
    "Size",
    "Date modified",
    "Date created",
];
/// The column "Path".
pub const PATH: usize = 2;
/// The sort each column stands for.
pub const KEYS: [SortKey; 6] = [
    SortKey::Name,
    SortKey::Extension,
    SortKey::Folder,
    SortKey::Size,
    SortKey::Modified,
    SortKey::Created,
];
/// Widths when nothing is saved.
pub const DEFAULT: Widths = [0.27, 0.07, 0.28, 0.08, 0.15, 0.15];
/// The columns of the paired computers' table; their sorts are
/// [`crate::peer_table::KEYS`].
pub const PEER_HEADINGS: [&str; 7] = [
    "Name",
    "Type",
    "Path",
    "Size",
    "Date modified",
    "Date created",
    "Computer",
];
pub const PEER_DEFAULT: PeerWidths = [0.23, 0.07, 0.22, 0.08, 0.145, 0.145, 0.11];
/// The narrowest a column may be dragged.
pub const MIN: f32 = 0.05;

/// The ending of a file's name; a folder has none.
pub fn ending(name: &str, is_dir: bool) -> &str {
    if is_dir {
        return "";
    }
    name.rsplit_once('.').map_or("", |(_, ending)| ending)
}

/// What the column Type shows.
pub fn kind(name: &str, is_dir: bool) -> &str {
    if is_dir {
        "Folder"
    } else {
        ending(name, false)
    }
}

/// Saved widths: `None` when they were saved for fewer columns.
pub fn saved<'de, D: Deserializer<'de>, const N: usize>(
    d: D,
) -> Result<Option<[f32; N]>, D::Error> {
    let widths = Vec::<f32>::deserialize(d)?;
    if widths.len() < N {
        return Ok(None);
    }
    let count = widths.len();
    let all = <[f32; N]>::try_from(widths);
    all.map(Some)
        .map_err(|_| serde::de::Error::invalid_length(count, &"a width for each column"))
}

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
        let w = resize(DEFAULT, 2, 0.02);
        let moved = |i: usize, by: f32| (w[i] - DEFAULT[i] - by).abs() < 1e-6;
        assert!(moved(2, 0.02) && moved(3, -0.02));
        assert!(moved(0, 0.0) && moved(1, 0.0) && moved(4, 0.0) && moved(5, 0.0));
        assert!(valid(&w));
        // No column gets narrower than MIN, whichever way.
        let w = resize(DEFAULT, 2, 1.0);
        assert!((w[3] - MIN).abs() < 1e-6);
        let w = resize(DEFAULT, 2, -1.0);
        assert!((w[2] - MIN).abs() < 1e-6);
        assert!(valid(&w));
        // No edge after the last column; bad input changes nothing.
        assert_eq!(resize(DEFAULT, 5, 0.1), DEFAULT);
        assert_eq!(resize(DEFAULT, 0, f32::NAN), DEFAULT);
    }

    #[test]
    fn the_type_is_the_ending_of_the_name() {
        for (name, is_dir, kind) in [
            ("plan.PDF", false, "PDF"),
            ("a.tar.gz", false, "gz"),
            ("README", false, ""),
            ("ends.", false, ""),
            ("music.old", true, "Folder"),
        ] {
            assert_eq!(super::kind(name, is_dir), kind, "{name}");
        }
    }

    #[test]
    fn each_column_has_a_heading_a_sort_and_a_width() {
        let own = [
            "Name",
            "Type",
            "Path",
            "Size",
            "Date modified",
            "Date created",
        ];
        assert_eq!(HEADINGS, own);
        assert_eq!((HEADINGS[PATH], KEYS[PATH]), ("Path", SortKey::Folder));
        assert_eq!(PEER_HEADINGS[..6], own);
        assert_eq!(PEER_HEADINGS[6], "Computer");
        assert_eq!((KEYS[1], KEYS[5]), (SortKey::Extension, SortKey::Created));
        for (peer, key) in crate::peer_table::KEYS.iter().zip(KEYS) {
            assert_eq!(*peer, crate::peer_table::By::Rows(key));
        }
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
        assert!((e[1] - DEFAULT[0] * 1000.0).abs() < 1e-3);
        assert!((e[6] - 1000.0).abs() < 1e-3);
    }
}

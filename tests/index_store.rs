//! index-store: search, sorting, updates, volumes, saving and loading.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::{synthetic_entries, test_dir};
use index_store::fold::fold;
use index_store::*;

const C: VolumeId = VolumeId(1);
const D: VolumeId = VolumeId(2);

fn info(id: VolumeId, root: &str) -> VolumeInfo {
    VolumeInfo {
        id,
        root: root.into(),
        separator: '\\',
        label: root.into(),
        root_key: 0,
    }
}

fn file(key: u64, parent: u64, name: &str) -> NewEntry {
    NewEntry {
        key,
        parent,
        name: name.into(),
        size: key * 100,
        modified: 1_700_000_000 + key as i64,
        created: 1_600_000_000,
        is_dir: false,
        hidden: false,
        system: false,
    }
}

fn folder(key: u64, parent: u64, name: &str) -> NewEntry {
    NewEntry {
        is_dir: true,
        size: 0,
        ..file(key, parent, name)
    }
}

fn upserts(entries: Vec<NewEntry>) -> Vec<Change> {
    entries.into_iter().map(Change::Upsert).collect()
}

fn index_with(entries: Vec<NewEntry>) -> Index {
    let index = Index::new();
    index.add_volume(info(C, r"C:\")).unwrap();
    index.apply(C, upserts(entries)).unwrap();
    index
}

fn all(index: &Index, text: &str, sort: SortKey, descending: bool) -> SearchResult {
    let mut req = SearchRequest::text(text);
    req.sort = sort;
    req.descending = descending;
    req.end = 100_000;
    index.search(&req)
}

fn names(r: &SearchResult) -> Vec<&str> {
    r.rows.iter().map(|r| r.name.as_str()).collect()
}

/// The order each sort key promises, worked out from a row alone.
/// Every column the index can sort by.
const ALL_SORTS: [SortKey; 7] = [
    SortKey::Name,
    SortKey::Path,
    SortKey::Size,
    SortKey::Modified,
    SortKey::Created,
    SortKey::Extension,
    SortKey::Attributes,
];

fn reference_key(row: &Row, sort: SortKey) -> (Vec<u8>, i128, Vec<u8>, String) {
    let first = if sort == SortKey::Extension {
        if row.is_dir {
            Vec::new()
        } else {
            row.name
                .rsplit_once('.')
                .map_or(Vec::new(), |(_, ext)| fold(ext))
        }
    } else if sort == SortKey::Path {
        let mut p = fold(r"C:\");
        p.push(0);
        let rest = row.folder.strip_prefix(r"C:\").unwrap_or("");
        let parts: Vec<Vec<u8>> = rest
            .split('\\')
            .filter(|s| !s.is_empty())
            .map(fold)
            .collect();
        p.extend(parts.join(&0u8));
        p
    } else {
        Vec::new()
    };
    let number = match sort {
        SortKey::Size => row.size as i128,
        SortKey::Modified => row.modified as i128,
        SortKey::Created => row.created as i128,
        SortKey::Attributes => {
            i128::from(row.is_dir) | i128::from(row.hidden) << 1 | i128::from(row.system) << 2
        }
        _ => 0,
    };
    (first, number, fold(&row.name), row.name.clone())
}

#[test]
fn folders_are_removed_by_their_names_in_one_step() {
    let entries = || {
        vec![
            folder(1, 0, "Work"),
            folder(2, 1, "old"),
            file(3, 2, "a.txt"),
            folder(4, 1, "Old"),
            file(5, 4, "b.txt"),
            folder(6, 0, "raw"),
            file(7, 6, "c.txt"),
            file(8, 0, "kept.txt"),
        ]
    };
    let path = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    for lookup in [false, true] {
        let index = index_with(entries());
        index.set_lookup(C, lookup);
        index.remove_folders(C, &[path(&["Work", "none"])], true);
        assert_eq!(index.len(), 8);
        index.remove_folders(C, &[path(&["Work", "Old"]), path(&["RAW"])], true);
        assert_eq!(index.len(), 6);
        assert_eq!(all(&index, "b.txt", SortKey::Name, false).total, 0);
        index.remove_folders(C, &[path(&["work", "OLD"]), path(&["RAW"])], false);
        assert_eq!(
            names(&all(&index, "", SortKey::Name, false)),
            ["kept.txt", "Work"]
        );
        let found = index.find_path(C, &["Work"]);
        assert_eq!(found, lookup.then_some(1), "the lookup is as it was");
    }
}

#[test]
fn entries_not_wanted_any_more_are_not_switched_in() {
    let index = index_with(vec![file(1, 0, "now.txt")]);
    let old = || vec![file(2, 0, "old.txt")];
    assert!(index.replace_if(C, old(), &|| false).is_none());
    assert_eq!(names(&all(&index, "", SortKey::Name, false)), ["now.txt"]);
    assert!(index.replace_if(C, old(), &|| true).is_some());
    assert_eq!(names(&all(&index, "", SortKey::Name, false)), ["old.txt"]);
}

#[test]
fn a_change_and_a_place_not_wanted_any_more_are_not_taken() {
    let index = index_with(vec![file(1, 0, "now.txt")]);
    index.set_cursor(C, b"now".to_vec());
    let old = || vec![Change::Upsert(file(2, 0, "old.txt"))];
    assert!(index.apply_if(C, old(), &|| false).is_none());
    assert!(!index.set_cursor_if(C, b"old".to_vec(), &|| false));
    assert_eq!(all(&index, "", SortKey::Name, false).total, 1);
    assert_eq!(index.cursor(C).unwrap(), b"now");
    assert!(index.apply_if(C, old(), &|| true).is_some());
    assert!(index.set_cursor_if(C, b"old".to_vec(), &|| true));
    assert_eq!(all(&index, "", SortKey::Name, false).total, 2);
    assert_eq!(index.cursor(C).unwrap(), b"old");
}

#[test]
fn finds_parts_of_names_ignoring_case() {
    let index = index_with(vec![
        file(1, 0, "Invoice_2026.pdf"),
        file(2, 0, "old INVOICE.docx"),
        file(3, 0, "report.txt"),
        file(4, 0, "\u{41C}\u{41E}\u{420}\u{415}.jpg"),
    ]);
    assert_eq!(all(&index, "invoice", SortKey::Name, false).total, 2);
    assert_eq!(
        names(&all(&index, "VOICE 2026", SortKey::Name, false)),
        ["Invoice_2026.pdf"]
    );
    assert_eq!(
        names(&all(&index, "\u{43C}\u{43E}\u{440}", SortKey::Name, false)),
        ["\u{41C}\u{41E}\u{420}\u{415}.jpg"]
    );
    assert_eq!(all(&index, "", SortKey::Name, false).total, 4);

    let mut req = SearchRequest::text("INVOICE");
    req.match_case = true;
    assert_eq!(names(&index.search(&req)), ["old INVOICE.docx"]);
}

#[test]
fn totals_match_a_plain_count() {
    let entries = synthetic_entries(20_000, 7);
    let expected = entries
        .iter()
        .filter(|e| {
            let f = fold(&e.name);
            let f = String::from_utf8(f).unwrap();
            f.contains("invoice") && f.contains("pdf")
        })
        .count();
    let index = index_with(entries);
    assert_eq!(
        all(&index, "Invoice PDF", SortKey::Name, false).total as usize,
        expected
    );
}

#[test]
fn every_sort_order_holds_both_ways() {
    let index = index_with(synthetic_entries(3_000, 11));
    for sort in ALL_SORTS {
        for descending in [false, true] {
            let r = all(&index, "", sort, descending);
            assert_eq!(r.rows.len(), 3_000);
            for pair in r.rows.windows(2) {
                let (a, b) = (reference_key(&pair[0], sort), reference_key(&pair[1], sort));
                if descending {
                    assert!(a >= b, "{sort:?} desc: {a:?} before {b:?}");
                } else {
                    assert!(a <= b, "{sort:?}: {a:?} before {b:?}");
                }
            }
        }
    }
}

#[test]
fn click_sorted_orders_handle_odd_dates_and_extensions() {
    let names = [
        "a.JPG",
        "b.jpg",
        "c.\u{C9}t\u{E9}",
        "d.\u{E9}t\u{E9}",
        "e.\u{C9}T\u{C9}",
        "noext",
        "f.",
        "g.tar.gz",
        "same.txt",
        "Same.TXT",
        "same.txt",
    ];
    let dates = [i64::MIN, -5_000_000_000, -1, 0, 1, 1_600_000_000, i64::MAX];
    let mut entries = vec![folder(1, 0, "dir.x"), folder(2, 1, "\u{C9}t\u{E9}.d")];
    for k in 0..330u64 {
        let i = k as usize;
        let mut e = file(10 + k, [0, 1, 2][i % 3], names[i % names.len()]);
        e.created = dates[i % dates.len()];
        e.hidden = i % 4 == 1;
        e.system = i % 5 == 2;
        e.is_dir = i.is_multiple_of(13);
        entries.push(e);
    }
    let index = index_with(entries);
    for sort in [SortKey::Created, SortKey::Extension, SortKey::Attributes] {
        for descending in [false, true] {
            let full = all(&index, "", sort, descending);
            assert_eq!(full.rows.len(), 332);
            for pair in full.rows.windows(2) {
                let (a, b) = (reference_key(&pair[0], sort), reference_key(&pair[1], sort));
                if descending {
                    assert!(a >= b, "{sort:?} desc: {a:?} before {b:?}");
                } else {
                    assert!(a <= b, "{sort:?}: {a:?} before {b:?}");
                }
            }
            for start in [0, 1, 7, 100, 331, 332] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = start + 9;
                let want = &full.rows[(start as usize).min(332)..(start as usize + 9).min(332)];
                assert_eq!(
                    index.search(&req).rows,
                    want,
                    "{sort:?} {descending} {start}"
                );
            }
        }
    }
}

/// Over several blocks of 65,536 entries, every window of the orders
/// without a kept list holds the rows a sort from scratch puts there.
#[test]
fn click_sorted_windows_over_several_blocks_match_a_reference() {
    let count = 140_000;
    let index = index_with(synthetic_entries(count, 55));
    // A search hands out at most 100,000 rows: fetched in two parts.
    let mut every = Vec::new();
    for start in [0, 70_000] {
        let mut req = SearchRequest::text("");
        req.start = start;
        req.end = start + 70_000;
        every.extend(index.search(&req).rows);
    }
    assert_eq!(every.len(), count);
    for sort in [SortKey::Created, SortKey::Extension, SortKey::Attributes] {
        let mut keys: Vec<_> = every.iter().map(|r| reference_key(r, sort)).collect();
        keys.sort();
        for descending in [false, true] {
            if descending {
                keys.reverse();
            }
            for start in [0u32, 990, 65_530, 70_000, 139_990] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = start + 20;
                let got: Vec<_> = index
                    .search(&req)
                    .rows
                    .iter()
                    .map(|r| reference_key(r, sort))
                    .collect();
                let to = (start as usize + 20).min(count);
                assert_eq!(
                    got,
                    keys[start as usize..to],
                    "{sort:?} {descending} {start}"
                );
            }
            if descending {
                keys.reverse();
            }
        }
    }
}

fn assert_sorted(index: &Index, when: &str) {
    for sort in ALL_SORTS {
        let r = all(index, "", sort, false);
        assert_eq!(r.rows.len(), index.len(), "{when}: {sort:?} rows");
        for pair in r.rows.windows(2) {
            let (a, b) = (reference_key(&pair[0], sort), reference_key(&pair[1], sort));
            assert!(a <= b, "{when}: {sort:?}: {a:?} before {b:?}");
        }
    }
}

#[test]
fn orders_hold_after_small_batches_of_every_kind() {
    let entries = synthetic_entries(3_000, 5);
    let folders: Vec<u64> = entries.iter().filter(|e| e.is_dir).map(|e| e.key).collect();
    let mut folder_names: std::collections::HashMap<u64, String> = entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| (e.key, e.name.clone()))
        .collect();
    let index = index_with(entries);
    let mut next = 100_000u64;
    for round in 0..12u64 {
        let pick = |i: u64| folders[((round * 37 + i * 11) % folders.len() as u64) as usize];
        let changes = match round % 4 {
            // New folders with files inside, in the same batch.
            0 => {
                let mut c = Vec::new();
                for i in 0..5 {
                    let f = next;
                    next += 1;
                    c.push(Change::Upsert(folder(
                        f,
                        pick(i),
                        &format!("New {round} {i}"),
                    )));
                    c.push(Change::Upsert(file(next, f, &format!("inside {i}.txt"))));
                    next += 1;
                }
                c
            }
            // A folder renamed, so everything below it moves in path order.
            1 => {
                let (key, name) = (pick(0), format!("AAA renamed {round}"));
                folder_names.insert(key, name.clone());
                vec![Change::Upsert(folder(key, 0, &name))]
            }
            // A folder moved to the top, keeping its name.
            2 => {
                let key = pick(1);
                vec![Change::Upsert(folder(key, 0, &folder_names[&key]))]
            }
            // Files removed and a new file at the top.
            _ => {
                next += 1;
                vec![
                    Change::Remove {
                        key: round * 13 + 1,
                    },
                    Change::Remove {
                        key: round * 13 + 2,
                    },
                    Change::Upsert(file(next, 0, "top file.txt")),
                ]
            }
        };
        index.apply(C, changes).unwrap();
        assert_sorted(&index, &format!("round {round}"));
    }
}

#[test]
fn path_order_holds_after_renames_and_moves_of_every_kind() {
    let entries = synthetic_entries(4_000, 51);
    let mut folders: std::collections::HashMap<u64, (u64, String)> = entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| (e.key, (e.parent, e.name.clone())))
        .collect();
    let index = index_with(entries);
    let mut keys: Vec<u64> = folders.keys().copied().collect();
    keys.sort_unstable();
    let mut seed = 7u64;
    let mut rand = move |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((seed >> 33) % n as u64) as usize
    };
    let mut next = 500_000u64;
    for round in 0..150 {
        let mut changes = Vec::new();
        for _ in 0..1 + rand(4) {
            let key = keys[rand(keys.len())];
            let (parent, name) = folders[&key].clone();
            match rand(6) {
                // Renamed in place.
                0 => {
                    let name = format!("{} r{round}", ["aa", "Zz", "mm"][rand(3)]);
                    changes.push(Change::Upsert(folder(key, parent, &name)));
                    folders.insert(key, (parent, name));
                }
                // Case changed only.
                1 => {
                    let name = name.to_uppercase();
                    changes.push(Change::Upsert(folder(key, parent, &name)));
                    folders.insert(key, (parent, name));
                }
                // Moved into another folder, or to the top. A move into its
                // own subtree is refused by the index and waits at the top.
                2 => {
                    let to = if rand(4) == 0 {
                        0
                    } else {
                        keys[rand(keys.len())]
                    };
                    if to != key {
                        changes.push(Change::Upsert(folder(key, to, &name)));
                        folders.insert(key, (to, name));
                    }
                }
                // Turned into a file, and back into a folder later on.
                3 => {
                    changes.push(Change::Upsert(file(key, parent, &name)));
                    if rand(2) == 0 {
                        changes.push(Change::Upsert(folder(key, parent, &name)));
                    }
                }
                // A new folder with a folder and a file inside.
                4 => {
                    let (a, b) = (next, next + 1);
                    next += 3;
                    changes.push(Change::Upsert(folder(a, key, &format!("new {round}"))));
                    changes.push(Change::Upsert(folder(b, a, "inner")));
                    changes.push(Change::Upsert(file(next - 1, b, "deep.txt")));
                    folders.insert(a, (key, format!("new {round}")));
                    folders.insert(b, (a, "inner".into()));
                    keys.extend([a, b]);
                }
                // The folder becomes a folder again (if it was a file).
                _ => {
                    changes.push(Change::Upsert(folder(key, parent, &name)));
                }
            }
        }
        index.apply(C, changes).unwrap();
        assert!(!all(&index, "", SortKey::Path, false).settling);
        assert_sorted(&index, &format!("round {round}"));
    }
}

/// Folders A and B at the top with a file each, plus filler so later
/// batches are merged rather than sorted from scratch.
fn two_folders() -> Index {
    let mut entries = vec![
        folder(10, 0, "A"),
        folder(20, 0, "B"),
        file(1, 10, "x.txt"),
        file(2, 20, "m.txt"),
    ];
    entries.extend((0..100).map(|i| file(1000 + i, 0, &format!("filler {i}.txt"))));
    index_with(entries)
}

fn folder_of(index: &Index, name: &str) -> String {
    let r = all(index, name, SortKey::Name, false);
    assert_eq!(r.rows.len(), 1, "{name}");
    r.rows[0].folder.clone()
}

#[test]
fn a_removed_folder_lets_go_of_what_is_left_inside() {
    let index = two_folders();
    index.apply(C, vec![Change::Remove { key: 10 }]).unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\");
    index
        .apply(C, vec![Change::Upsert(file(3, 20, "a.txt"))])
        .unwrap();
    assert_sorted(&index, "after removal and insert");
    // The folder comes back: what waited for it moves back in.
    index
        .apply(C, vec![Change::Upsert(folder(10, 0, "A"))])
        .unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\A");
    assert_sorted(&index, "after the folder came back");
}

#[test]
fn a_folder_removed_and_added_again_in_one_batch_keeps_its_contents() {
    let index = two_folders();
    index
        .apply(
            C,
            vec![
                Change::Remove { key: 10 },
                Change::Upsert(folder(10, 0, "A again")),
            ],
        )
        .unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\A again");
    assert_sorted(&index, "remove then add");

    // Added and removed in one batch, with a file waiting for it.
    index
        .apply(C, vec![Change::Upsert(file(5, 30, "early.txt"))])
        .unwrap();
    index
        .apply(
            C,
            vec![
                Change::Upsert(folder(30, 0, "Brief")),
                Change::Remove { key: 30 },
            ],
        )
        .unwrap();
    assert_eq!(folder_of(&index, "early.txt"), r"C:\");
    index
        .apply(C, vec![Change::Upsert(folder(30, 20, "Late"))])
        .unwrap();
    assert_eq!(folder_of(&index, "early.txt"), r"C:\B\Late");
    assert_sorted(&index, "add then remove");
}

#[test]
fn a_folder_cannot_hold_itself() {
    let index = two_folders();
    let report = index
        .apply(C, vec![Change::Upsert(folder(40, 40, "Self"))])
        .unwrap();
    assert_eq!(report.rejected, 1);
    index
        .apply(C, vec![Change::Upsert(folder(11, 10, "Inner"))])
        .unwrap();
    // A moved under its own child: refused, A waits at the top instead.
    index
        .apply(C, vec![Change::Upsert(folder(10, 11, "A"))])
        .unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\A");
    assert_eq!(folder_of(&index, "Inner"), r"C:\A");
    assert_sorted(&index, "after the refused move");
    let dir = test_dir("loop");
    index.save(&dir.join("index.bin")).unwrap();
    Index::load(&dir.join("index.bin")).unwrap();
}

#[test]
fn values_a_saved_index_cannot_hold_are_refused() {
    let index = two_folders();
    assert!(!index.set_cursor(C, vec![0; MAX_CURSOR_BYTES + 1]));
    assert!(index.set_cursor(C, vec![0; MAX_CURSOR_BYTES]));
    let mut long = info(D, r"D:\");
    long.label = "x".repeat(MAX_LABEL_BYTES + 1);
    assert!(index.add_volume(long).is_err());
    let dir = test_dir("limits");
    index.save(&dir.join("index.bin")).unwrap();
    let back = Index::load(&dir.join("index.bin")).unwrap();
    assert_eq!(back.cursor(C).unwrap().len(), MAX_CURSOR_BYTES);
}

#[test]
fn windows_are_slices_of_the_full_order() {
    let index = index_with(synthetic_entries(5_000, 3));
    let full = all(&index, "a", SortKey::Size, true);
    for (start, end) in [
        (0, 60),
        (60, 120),
        (1000, 1060),
        (full.rows.len() as u32 - 10, full.rows.len() as u32 + 50),
    ] {
        let mut req = SearchRequest::text("a");
        req.sort = SortKey::Size;
        req.descending = true;
        req.start = start;
        req.end = end;
        let part = index.search(&req);
        assert_eq!(part.total, full.total);
        let want = &full.rows[start as usize..(end as usize).min(full.rows.len())];
        assert_eq!(part.rows, want);
    }
}

#[test]
fn rename_move_and_remove_show_up() {
    let index = index_with(vec![
        folder(10, 0, "Docs"),
        folder(11, 10, "2026"),
        file(1, 11, "tax.pdf"),
        file(2, 10, "notes.txt"),
    ]);
    let r = all(&index, "tax", SortKey::Name, false);
    assert_eq!(r.rows[0].folder, r"C:\Docs\2026");

    // Renaming a folder changes the path of everything below it.
    index
        .apply(C, vec![Change::Upsert(folder(10, 0, "Papers"))])
        .unwrap();
    assert_eq!(
        all(&index, "tax", SortKey::Name, false).rows[0].folder,
        r"C:\Papers\2026"
    );

    // Moving a file.
    index
        .apply(C, vec![Change::Upsert(file(1, 0, "tax.pdf"))])
        .unwrap();
    assert_eq!(
        all(&index, "tax", SortKey::Name, false).rows[0].folder,
        r"C:\"
    );

    // Renaming a file.
    index
        .apply(C, vec![Change::Upsert(file(2, 10, "minutes.txt"))])
        .unwrap();
    assert_eq!(all(&index, "notes", SortKey::Name, false).total, 0);
    assert_eq!(all(&index, "minutes", SortKey::Name, false).total, 1);

    // Removing.
    let report = index
        .apply(
            C,
            vec![Change::Remove { key: 1 }, Change::Remove { key: 99 }],
        )
        .unwrap();
    assert_eq!(report.removed, 1);
    assert_eq!(all(&index, "tax", SortKey::Name, false).total, 0);
    assert_eq!(index.len(), 3);

    // Sorted lists stay right after many small batches.
    for i in 0..200u64 {
        index
            .apply(
                C,
                vec![Change::Upsert(file(
                    1000 + i,
                    11,
                    &format!("item {}.txt", 199 - i),
                ))],
            )
            .unwrap();
    }
    let r = all(&index, "item", SortKey::Name, false);
    assert_eq!(r.total, 200);
    assert!(
        r.rows
            .windows(2)
            .all(|w| fold(&w[0].name) <= fold(&w[1].name))
    );
}

#[test]
fn children_that_arrive_before_their_folder_are_placed_later() {
    let index = index_with(vec![file(1, 50, "early.txt")]);
    assert_eq!(
        all(&index, "early", SortKey::Name, false).rows[0].folder,
        r"C:\"
    );
    index
        .apply(C, vec![Change::Upsert(folder(50, 0, "Late"))])
        .unwrap();
    assert_eq!(
        all(&index, "early", SortKey::Name, false).rows[0].folder,
        r"C:\Late"
    );

    // Within one batch, order does not matter.
    let index = index_with(vec![file(1, 50, "early.txt"), folder(50, 0, "Same batch")]);
    assert_eq!(
        all(&index, "early", SortKey::Name, false).rows[0].folder,
        r"C:\Same batch"
    );
}

#[test]
fn a_file_with_two_names_is_listed_twice() {
    let index = index_with(vec![
        folder(10, 0, "A"),
        folder(11, 0, "B"),
        file(1, 10, "shared.dat"),
        file(2, 11, "shared.dat"),
    ]);
    let r = all(&index, "shared", SortKey::Path, false);
    let folders: Vec<&str> = r.rows.iter().map(|r| r.folder.as_str()).collect();
    assert_eq!(folders, [r"C:\A", r"C:\B"]);
}

#[test]
fn bad_entries_refused() {
    let index = Index::new();
    index.add_volume(info(C, r"C:\")).unwrap();
    let report = index
        .apply(
            C,
            upserts(vec![
                file(1, 0, ""),
                file(2, 0, r"a\b"),
                file(3, 0, "nul\0"),
                file(0, 0, "root key"),
                file(4, 0, &"x".repeat(MAX_NAME_BYTES + 1)),
                file(5, 0, "fine.txt"),
            ]),
        )
        .unwrap();
    assert_eq!(report.rejected, 5);
    assert_eq!(report.added, 1);
}

#[test]
fn empty_and_reversed_windows_give_no_rows() {
    let one = index_with(synthetic_entries(2_000, 21));
    let two = Index::new();
    two.add_volume(info(C, r"C:\")).unwrap();
    two.add_volume(info(D, r"D:\")).unwrap();
    two.apply(C, upserts(synthetic_entries(1_000, 22))).unwrap();
    two.apply(D, upserts(synthetic_entries(1_000, 23))).unwrap();
    for index in [&one, &two] {
        for sort in ALL_SORTS {
            for (start, end) in [(0, 0), (5, 5), (7, 3)] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.start = start;
                req.end = end;
                let r = index.search(&req);
                assert!(r.rows.is_empty(), "{sort:?} {start}..{end}");
                assert_eq!(r.total, 2_000);
            }
        }
    }
}

#[test]
fn windows_over_several_volumes_are_slices_of_the_full_order() {
    let index = Index::new();
    index.add_volume(info(C, r"C:\")).unwrap();
    index.add_volume(info(D, r"D:\")).unwrap();
    // The same names on both volumes, so many keys tie across volumes.
    index
        .apply(C, upserts(synthetic_entries(1_500, 31)))
        .unwrap();
    index
        .apply(D, upserts(synthetic_entries(1_500, 31)))
        .unwrap();
    for sort in ALL_SORTS {
        for descending in [false, true] {
            let full = all(&index, "", sort, descending);
            assert_eq!(full.rows.len(), 3_000);
            if sort != SortKey::Path {
                for pair in full.rows.windows(2) {
                    let (a, b) = (reference_key(&pair[0], sort), reference_key(&pair[1], sort));
                    if descending {
                        assert!(a >= b, "{sort:?} desc: {a:?} before {b:?}");
                    } else {
                        assert!(a <= b, "{sort:?}: {a:?} before {b:?}");
                    }
                }
            }
            for (start, end) in [(0, 40), (37, 90), (1_490, 1_510), (2_990, 3_100)] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = end;
                let want = &full.rows[start as usize..(end as usize).min(3_000)];
                assert_eq!(
                    index.search(&req).rows,
                    want,
                    "{sort:?} {descending} {start}"
                );
            }
        }
    }
}

#[test]
fn windows_of_every_order_are_slices_of_the_full_order() {
    let index = index_with(synthetic_entries(2_000, 81));
    for sort in ALL_SORTS {
        for descending in [false, true] {
            let full = all(&index, "", sort, descending);
            for start in [0, 1, 999, 1_995, 1_999, 2_000, 2_500] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = start + 5;
                let want = &full.rows[(start as usize).min(2_000)..(start as usize + 5).min(2_000)];
                assert_eq!(
                    index.search(&req).rows,
                    want,
                    "{sort:?} {descending} {start}"
                );
            }
        }
    }
}

#[test]
fn deep_windows_over_many_volumes_match_the_full_order() {
    let index = Index::new();
    for v in 0..10u32 {
        let id = VolumeId(10 + v);
        index.add_volume(info(id, &format!(r"V{v}:\"))).unwrap();
        // One volume stays empty; sizes differ widely.
        let count = [0, 1, 3, 40, 90, 200, 7, 350, 12, 600][v as usize];
        index
            .apply(id, upserts(synthetic_entries(count, 90 + v as u64)))
            .unwrap();
    }
    for sort in ALL_SORTS {
        for descending in [false, true] {
            let full = all(&index, "", sort, descending);
            assert_eq!(full.rows.len(), 1_303);
            for start in [1, 9, 10, 11, 500, 1_298, 1_303, 1_400] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = start + 5;
                let want = &full.rows[(start as usize).min(1_303)..(start as usize + 5).min(1_303)];
                assert_eq!(
                    index.search(&req).rows,
                    want,
                    "{sort:?} {descending} {start}"
                );
            }
        }
    }
}

#[test]
fn deep_windows_over_uneven_volumes_match_the_full_order() {
    let index = Index::new();
    for (id, root, count, seed) in [
        (C, r"C:\", 1_200, 61),
        (D, r"D:\", 150, 62),
        (VolumeId(3), r"E:\", 7, 63),
    ] {
        index.add_volume(info(id, root)).unwrap();
        index
            .apply(id, upserts(synthetic_entries(count, seed)))
            .unwrap();
    }
    for sort in ALL_SORTS {
        for descending in [false, true] {
            let full = all(&index, "", sort, descending);
            assert_eq!(full.rows.len(), 1_357);
            for start in [
                1, 2, 3, 6, 149, 150, 151, 700, 1_199, 1_300, 1_356, 1_357, 2_000,
            ] {
                let mut req = SearchRequest::text("");
                req.sort = sort;
                req.descending = descending;
                req.start = start;
                req.end = start + 5;
                let want = &full.rows[(start as usize).min(1_357)..(start as usize + 5).min(1_357)];
                assert_eq!(
                    index.search(&req).rows,
                    want,
                    "{sort:?} {descending} {start}"
                );
            }
        }
    }
}

#[test]
fn path_order_over_nested_roots_matches_a_reference() {
    // The second root lies inside the first, so their paths interleave.
    let roots = [(C, r"C:\"), (D, r"C:\x")];
    let index = Index::new();
    for (i, (id, root)) in roots.iter().enumerate() {
        index.add_volume(info(*id, root)).unwrap();
        let mut entries = synthetic_entries(1_500, 70 + i as u64);
        entries.push(folder(90_000, 0, "x"));
        entries.push(file(90_001, 90_000, "inside x.txt"));
        index.apply(*id, upserts(entries)).unwrap();
    }
    let key = |row: &Row| {
        let root = roots.iter().find(|(id, _)| *id == row.volume).unwrap().1;
        let mut p = fold(root);
        p.push(0);
        let rest = row.folder.strip_prefix(root).unwrap();
        let parts: Vec<Vec<u8>> = rest
            .split('\\')
            .filter(|s| !s.is_empty())
            .map(fold)
            .collect();
        p.extend(parts.join(&0u8));
        (p, row.volume, fold(&row.name), row.name.clone())
    };
    for descending in [false, true] {
        let r = all(&index, "", SortKey::Path, descending);
        assert_eq!(r.rows.len(), 3_004);
        for pair in r.rows.windows(2) {
            let (a, b) = (key(&pair[0]), key(&pair[1]));
            if descending {
                assert!(a >= b, "desc: {a:?} before {b:?}");
            } else {
                assert!(a <= b, "{a:?} before {b:?}");
            }
        }
    }
}

#[test]
fn a_folder_that_becomes_a_file_lets_go_of_its_contents() {
    let index = two_folders();
    index
        .apply(C, vec![Change::Upsert(file(10, 0, "A"))])
        .unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\");
    // New entries naming the file as their folder wait at the top too.
    index
        .apply(C, vec![Change::Upsert(file(4, 10, "y.txt"))])
        .unwrap();
    assert_eq!(folder_of(&index, "y.txt"), r"C:\");
    assert_sorted(&index, "after the folder became a file");
    index
        .apply(C, vec![Change::Upsert(folder(10, 0, "A"))])
        .unwrap();
    assert_eq!(folder_of(&index, "x.txt"), r"C:\A");
    assert_eq!(folder_of(&index, "y.txt"), r"C:\A");
    assert_sorted(&index, "after it became a folder again");
}

#[test]
fn renames_between_plain_and_other_letters_keep_matching() {
    let mut entries = synthetic_entries(500, 41);
    entries.push(file(90_001, 0, "Kelvin.txt"));
    entries.push(file(90_002, 0, "plain.txt"));
    let index = index_with(entries);
    let found = |text: &str| {
        all(&index, text, SortKey::Name, false)
            .rows
            .iter()
            .any(|r| r.name == "plain.txt" || r.name.contains("COLE") || r.name.contains("cole"))
    };
    // The Kelvin sign lower-cases to a plain k.
    assert_eq!(
        names(&all(&index, "\u{212A}elvin", SortKey::Name, false)),
        ["Kelvin.txt"]
    );
    assert!(found("PLAIN"));
    for (name, plain_hit, other_hit) in [
        ("\u{C9}COLE.txt", false, true),
        ("\u{E9}cole.txt", false, true),
        ("ECOLE.txt", true, false),
        ("plain.txt", false, false),
    ] {
        index
            .apply(C, vec![Change::Upsert(file(90_002, 0, name))])
            .unwrap();
        assert_eq!(found("ecole"), plain_hit, "{name}: plain term");
        assert_eq!(found("\u{C9}COLE"), other_hit, "{name}: other term");
        assert_sorted(&index, name);
    }
    assert!(found("PLAIN"));
    let dir = test_dir("index-renames");
    let path = dir.join("index.bin");
    index.save(&path).unwrap();
    same_results(&index, &Index::load(&path).unwrap());
}

#[test]
fn volumes_are_separate_and_searched_together() {
    let index = Index::new();
    index.add_volume(info(C, r"C:\")).unwrap();
    index.add_volume(info(D, r"D:\")).unwrap();
    assert!(index.add_volume(info(C, r"X:\")).is_err());
    index
        .apply(C, upserts(vec![file(1, 0, "b.txt"), file(2, 0, "d.txt")]))
        .unwrap();
    index
        .apply(D, upserts(vec![file(1, 0, "a.txt"), file(2, 0, "c.txt")]))
        .unwrap();

    let r = all(&index, "txt", SortKey::Name, false);
    assert_eq!(names(&r), ["a.txt", "b.txt", "c.txt", "d.txt"]);
    let r = all(&index, "txt", SortKey::Path, true);
    assert_eq!(r.rows[0].folder, r"D:\");

    let mut req = SearchRequest::text("txt");
    req.volumes = Some(vec![D]);
    assert_eq!(names(&index.search(&req)), ["a.txt", "c.txt"]);

    let mut req = SearchRequest::text("txt");
    req.start = 1;
    req.end = 3;
    assert_eq!(names(&index.search(&req)), ["b.txt", "c.txt"]);

    assert!(index.remove_volume(D));
    assert_eq!(
        names(&all(&index, "txt", SortKey::Name, false)),
        ["b.txt", "d.txt"]
    );
}

#[test]
fn a_folder_not_gone_into_is_told_from_one_that_is_gone() {
    let index = index_with(vec![
        folder(1, 0, "Photos"),
        file(2, 1, "a.jpg"),
        folder(3, 0, "Link"),
    ]);
    let empty = |names: &[&str]| index.ends_empty(C, names);
    assert!(!empty(&["photos"]));
    assert!(empty(&["link"]) && empty(&["Link", "album", "deep"]));
    assert!(!empty(&["Gone"]) && !empty(&["Photos", "gone"]));
}

#[test]
fn only_a_folder_takes_in_entries_that_wait_for_its_key() {
    let index = index_with(vec![file(1, 50, "inside.txt")]);
    // A file with the key the entry waits for holds nothing.
    index.apply(C, upserts(vec![file(50, 0, "plain")]));
    let place = || {
        all(&index, "inside", SortKey::Name, false).rows[0]
            .folder
            .clone()
    };
    assert_eq!(place(), r"C:\");
    // Once it is a folder, it does.
    index.apply(C, upserts(vec![folder(50, 0, "plain")]));
    assert_eq!(place(), r"C:\plain");
}

#[test]
fn a_search_ends_when_told_to_stop() {
    let index = index_with(synthetic_entries(200_000, 5));
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let looked = std::sync::atomic::AtomicUsize::new(0);
    let look = |_: &EntryView| {
        looked.fetch_add(1, Ordering::Relaxed);
        true
    };
    let after = |times: usize| {
        let (asked, look) = (&asked, &look);
        asked.store(0, Ordering::Relaxed);
        let stop = move || asked.fetch_add(1, Ordering::Relaxed) >= times;
        index.search(&SearchRequest {
            filter: Some(look),
            stop: Some(&stop),
            ..SearchRequest::text("")
        })
    };
    let r = after(1);
    assert!(r.stopped && r.rows.is_empty());
    // Only what was begun before the end was looked at.
    assert!(looked.load(Ordering::Relaxed) <= 1 << 16);
    let r = after(usize::MAX);
    assert!(!r.stopped && r.total == 200_000);
}

#[test]
fn a_hidden_volume_is_filled_out_of_sight_and_takes_over_in_one_step() {
    let index = Arc::new(index_with(vec![file(1, 0, "a.txt"), file(2, 0, "b.txt")]));
    index.add_hidden_volume(info(D, r"D:\")).unwrap();
    index.replace(D, vec![file(1, 0, "a.txt"), file(2, 0, "b.txt")]);
    index.apply(D, upserts(vec![file(3, 0, "c.txt")]));
    assert!(index.is_hidden(D) && !index.is_hidden(C));
    assert_eq!(index.volume_stats(D).unwrap().0, 3);
    let req = || SearchRequest {
        volumes: Some(vec![C, D]),
        ..SearchRequest::text("txt")
    };
    assert_eq!((index.len(), index.search(&req()).total), (2, 2));
    let path = test_dir("index-hidden").join("index.bin");
    index.save(&path).unwrap();
    assert_eq!(Index::load(&path).unwrap().volumes().len(), 1);

    // A search sees the old volume or the new one, never both or none.
    let done = Arc::new(AtomicBool::new(false));
    let searching = {
        let (index, done) = (Arc::clone(&index), Arc::clone(&done));
        thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let total = index.search(&SearchRequest::text("txt")).total;
                assert!(total == 2 || total == 3, "{total}");
            }
        })
    };
    thread::sleep(Duration::from_millis(20));
    assert!(!index.take_over(VolumeId(9), &[C]));
    assert!(index.take_over(D, &[C, VolumeId(8)]));
    thread::sleep(Duration::from_millis(20));
    done.store(true, Ordering::Relaxed);
    searching.join().unwrap();
    assert!(!index.is_hidden(D));
    assert_eq!((index.len(), index.search(&req()).total), (3, 3));
    assert_eq!(index.state(C), None);
}

#[test]
fn filter_sees_entry_fields() {
    let index = index_with(vec![
        file(1, 0, "small.txt"),
        file(50, 0, "big.txt"),
        folder(9, 0, "dir"),
    ]);
    let only_big = |e: &EntryView| !e.is_dir && e.size > 1000;
    let mut req = SearchRequest::text("");
    req.filter = Some(&only_big);
    assert_eq!(names(&index.search(&req)), ["big.txt"]);
}

#[test]
fn searches_keep_working_while_changes_pour_in() {
    let index = Arc::new(index_with(synthetic_entries(50_000, 5)));
    let stop = Arc::new(AtomicBool::new(false));
    let searcher = {
        let (index, stop) = (index.clone(), stop.clone());
        thread::spawn(move || {
            let mut slowest = Duration::ZERO;
            let mut searches = 0;
            while !stop.load(Ordering::Relaxed) {
                let start = Instant::now();
                let r = all(&index, "report", SortKey::Name, false);
                slowest = slowest.max(start.elapsed());
                assert!(
                    r.rows
                        .windows(2)
                        .all(|w| fold(&w[0].name) <= fold(&w[1].name))
                );
                searches += 1;
            }
            (searches, slowest)
        })
    };
    for batch in 0..50u64 {
        let changes = (0..500u64)
            .map(|i| {
                let key = 100_000 + batch * 500 + i;
                if i % 5 == 0 {
                    Change::Remove {
                        key: 1 + batch * 500 + i,
                    }
                } else {
                    Change::Upsert(file(key, 0, &format!("new report {key}.txt")))
                }
            })
            .collect();
        index.apply(C, changes).unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    let (searches, slowest) = searcher.join().unwrap();
    println!("{searches} searches during updates, slowest {slowest:?}");
    assert!(searches > 0);
    assert_eq!(
        all(&index, "new report", SortKey::Name, false).total,
        50 * 400
    );
}

#[test]
fn many_removals_are_cleared_out() {
    let index = index_with(synthetic_entries(130_000, 9));
    let before = index.memory_bytes();
    let removals = (1..=110_000u64).map(|key| Change::Remove { key }).collect();
    index.apply(C, removals).unwrap();
    assert_eq!(index.len(), 20_000);
    assert!(
        index.memory_bytes() < before,
        "memory should shrink after clearing out"
    );
    let r = all(&index, "", SortKey::Path, false);
    assert_eq!(r.total, 20_000);
    assert_eq!(r.rows.len(), 20_000);
}

fn sample_index() -> Index {
    let index = Index::new();
    index.add_volume(info(C, r"C:\")).unwrap();
    index.add_volume(info(D, r"\\nas\share")).unwrap();
    index
        .apply(C, upserts(synthetic_entries(5_000, 1)))
        .unwrap();
    index
        .apply(D, upserts(synthetic_entries(2_000, 2)))
        .unwrap();
    index
        .apply(
            C,
            vec![
                Change::Remove { key: 7 },
                Change::Upsert(file(9_999, 4_242, "waiting.txt")),
            ],
        )
        .unwrap();
    index.set_cursor(C, vec![1, 2, 3, 4]);
    index
}

fn same_results(a: &Index, b: &Index) {
    for sort in ALL_SORTS {
        for text in ["", "invoice", "\u{E9}lan"] {
            assert_eq!(
                all(a, text, sort, false),
                all(b, text, sort, false),
                "{sort:?} {text:?}"
            );
        }
    }
}

#[test]
fn save_and_load_give_the_same_index() {
    let dir = test_dir("index-save-load");
    let path = dir.join("index.bin");
    let index = sample_index();
    index.save(&path).unwrap();
    let loaded = Index::load(&path).unwrap();
    same_results(&index, &loaded);
    assert_eq!(loaded.cursor(C), Some(vec![1, 2, 3, 4]));
    assert_eq!(loaded.volumes(), index.volumes());

    // The waiting entry still finds its folder after loading.
    loaded
        .apply(C, vec![Change::Upsert(folder(4_242, 0, "Arrived"))])
        .unwrap();
    assert_eq!(
        all(&loaded, "waiting", SortKey::Name, false).rows[0].folder,
        r"C:\Arrived"
    );
}

#[test]
fn damaged_files_are_refused() {
    let dir = test_dir("index-damaged");
    let path = dir.join("index.bin");
    assert!(matches!(Index::load(&path), Err(LoadError::Missing)));

    sample_index().save(&path).unwrap();
    let good = std::fs::read(&path).unwrap();

    for at in [3, 20, good.len() / 2, good.len() - 2] {
        let mut bad = good.clone();
        bad[at] ^= 0x40;
        std::fs::write(&path, &bad).unwrap();
        assert!(
            matches!(Index::load(&path), Err(LoadError::Corrupt(_))),
            "flip at {at}"
        );
    }
    for len in [0, 10, good.len() / 3, good.len() - 1] {
        std::fs::write(&path, &good[..len]).unwrap();
        assert!(
            matches!(Index::load(&path), Err(LoadError::Corrupt(_))),
            "cut at {len}"
        );
    }
    let mut longer = good.clone();
    longer.extend_from_slice(b"more");
    std::fs::write(&path, &longer).unwrap();
    assert!(matches!(Index::load(&path), Err(LoadError::Corrupt(_))));
    let mut newer = good.clone();
    newer[8] = 99;
    std::fs::write(&path, &newer).unwrap();
    assert!(matches!(
        Index::load(&path),
        Err(LoadError::Outdated { format: 99 })
    ));
}

#[test]
fn leftover_temporary_file_does_not_matter() {
    let dir = test_dir("index-leftover");
    let path = dir.join("index.bin");
    let index = sample_index();
    index.save(&path).unwrap();
    std::fs::write(dir.join("index.bin.tmp"), b"half written").unwrap();
    let loaded = Index::load(&path).unwrap();
    assert_eq!(loaded.check_orders(), 0);
    same_results(&index, &loaded);
    index.save(&path).unwrap();
    same_results(&index, &Index::load(&path).unwrap());
}

/// Run by `save_killed_midway_keeps_the_old_file` in a child process: saves
/// a large index over and over until killed, or until the starting test's
/// go-ahead file is gone.
#[test]
#[ignore = "helper, started by another test"]
fn helper_save_forever() {
    let dir = centersearch_tests::small().join("index-kill");
    let go = dir.join("helper-go");
    if !go.exists() {
        return;
    }
    let index = index_with(synthetic_entries(300_000, 4));
    let path = dir.join("index.bin");
    std::fs::write(dir.join("ready"), b"").unwrap();
    while go.exists() {
        index.save(&path).unwrap();
    }
}

/// The helper's go-ahead file, removed when the starting test ends, even
/// when it fails.
struct GoAhead(std::path::PathBuf);

impl Drop for GoAhead {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A started helper, killed when the starting test ends, even when it fails.
struct Helper(std::process::Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the helper and waits until it saves.
fn start_helper(exe: &std::path::Path, ready: &std::path::Path) -> Helper {
    let _ = std::fs::remove_file(ready);
    let mut helper = Helper(
        Command::new(exe)
            .args(["--ignored", "--exact", "helper_save_forever", "--nocapture"])
            .spawn()
            .unwrap(),
    );
    let waited = Instant::now();
    while !ready.exists() {
        if let Some(status) = helper.0.try_wait().unwrap() {
            panic!("helper ended before it got ready: {status}");
        }
        assert!(
            waited.elapsed() < Duration::from_secs(120),
            "helper never got ready"
        );
        thread::sleep(Duration::from_millis(10));
    }
    helper
}

#[test]
fn save_killed_midway_keeps_the_old_file() {
    let dir = test_dir("index-kill");
    let path = dir.join("index.bin");
    let old = index_with(synthetic_entries(1_000, 8));
    old.save(&path).unwrap();
    let exe = std::env::current_exe().unwrap();

    let ready = dir.join("ready");
    let go = GoAhead(dir.join("helper-go"));
    std::fs::write(&go.0, b"").unwrap();
    for delay_ms in [0, 50, 150, 300, 600, 900] {
        let mut helper = start_helper(&exe, &ready);
        thread::sleep(Duration::from_millis(delay_ms));
        helper.0.kill().unwrap();
        helper.0.wait().unwrap();
        let loaded = Index::load(&path).expect("a whole file must remain after a kill");
        assert!(
            loaded.len() == 1_000 || loaded.len() == 300_000,
            "got {}",
            loaded.len()
        );
    }

    // A helper left behind stops by itself once the go-ahead file is gone.
    let mut helper = start_helper(&exe, &ready);
    drop(go);
    let waited = Instant::now();
    let status = loop {
        if let Some(status) = helper.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            waited.elapsed() < Duration::from_secs(30),
            "helper kept saving after the go-ahead file was removed"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "helper failed: {status}");
}

/// Measures speed and memory at 500,000 entries. Run in a release build:
///
///     cargo test --release --test index_store measure_500k -- --ignored --nocapture
#[test]
#[ignore = "measurement, run by hand"]
fn measure_500k() {
    measure(500_000);
}

/// As [`measure_500k`], at 10 million entries.
#[test]
#[ignore = "measurement, run by hand"]
fn measure_10m() {
    measure(10_000_000);
}

/// Makes Windows forget the file's cached contents: opening it once
/// without the cache does that. Elsewhere it does nothing, so the "cold"
/// loads there are warm.
fn drop_from_cache(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        let _ = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path);
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// The index file goes to the large (HDD) test folder.
fn measure(count: usize) {
    let entries = synthetic_entries(count, 2026);
    // The top folder with the most entries inside, to rename and move.
    let big = {
        let parent: std::collections::HashMap<u64, u64> =
            entries.iter().map(|e| (e.key, e.parent)).collect();
        let mut inside: std::collections::HashMap<u64, usize> = Default::default();
        for e in &entries {
            let mut cur = e.parent;
            while cur != 0 {
                let up = parent[&cur];
                if up == 0 {
                    *inside.entry(cur).or_default() += 1;
                }
                cur = up;
            }
        }
        let (&key, &n) = inside.iter().max_by_key(|(_, n)| **n).unwrap();
        let name = entries.iter().find(|e| e.key == key).unwrap().name.clone();
        (key, n, name)
    };
    let other_top = entries
        .iter()
        .find(|e| e.is_dir && e.parent == 0 && e.key != big.0)
        .unwrap()
        .key;

    let start = Instant::now();
    let index = index_with(entries);
    println!("{count} entries: built in {:?}", start.elapsed());
    println!(
        "memory (index's own count): {} MB",
        index.memory_bytes() / 1_000_000
    );

    for text in ["a", "invoice", "report pdf", "zzzz", "\u{E9}lan"] {
        for sort in [
            SortKey::Name,
            SortKey::Path,
            SortKey::Size,
            SortKey::Modified,
        ] {
            let mut req = SearchRequest::text(text);
            req.sort = sort;
            let _ = index.search(&req);
            let start = Instant::now();
            let rounds = 5;
            let mut total = 0;
            for _ in 0..rounds {
                total = index.search(&req).total;
            }
            println!(
                "search {text:?} by {sort:?}: {:?} per search, {total} matches",
                start.elapsed() / rounds
            );
        }
    }

    // Orders without a kept list: the first screen, and the last rows.
    for text in ["", "a", "invoice"] {
        for sort in [SortKey::Created, SortKey::Extension, SortKey::Attributes] {
            let mut req = SearchRequest::text(text);
            req.sort = sort;
            let total = index.search(&req).total as u32;
            let start = Instant::now();
            let _ = index.search(&req);
            let first = start.elapsed();
            req.start = total.saturating_sub(100);
            req.end = total;
            let start = Instant::now();
            let _ = index.search(&req);
            println!(
                "click {text:?} by {sort:?}: first screen {first:?}, last rows {:?}, {total} matches",
                start.elapsed()
            );
        }
    }

    let start = Instant::now();
    let changes = (0..1000u64)
        .map(|i| Change::Upsert(file(10_000_000_000 + i, 0, &format!("fresh {i}.txt"))))
        .collect();
    index.apply(C, changes).unwrap();
    println!("batch of 1000 new files applied in {:?}", start.elapsed());

    let start = Instant::now();
    let changes = (0..100u64)
        .map(|i| Change::Upsert(folder(20_000_000_000 + i, 0, &format!("fresh folder {i}"))))
        .collect();
    index.apply(C, changes).unwrap();
    println!("batch of 100 new folders applied in {:?}", start.elapsed());

    let start = Instant::now();
    let changes = vec![Change::Upsert(folder(20_000_000_000, 0, "renamed folder"))];
    index.apply(C, changes).unwrap();
    println!("one empty folder renamed in {:?}", start.elapsed());

    let (key, inside, name) = big;
    let start = Instant::now();
    index
        .apply(C, vec![Change::Upsert(folder(key, 0, "AAA renamed"))])
        .unwrap();
    println!(
        "folder with {inside} entries inside renamed in {:?}",
        start.elapsed()
    );
    let start = Instant::now();
    index
        .apply(C, vec![Change::Upsert(folder(key, other_top, &name))])
        .unwrap();
    println!(
        "same folder moved into another folder in {:?}",
        start.elapsed()
    );

    let dir = centersearch_tests::large_test_dir("measure");
    let path = dir.join("index.bin");
    let start = Instant::now();
    index.save(&path).unwrap();
    println!(
        "saved in {:?}, file {} MB",
        start.elapsed(),
        std::fs::metadata(&path).unwrap().len() / 1_000_000
    );
    let start = Instant::now();
    let loaded = Index::load(&path).unwrap();
    println!("loaded in {:?}", start.elapsed());
    assert_eq!(loaded.len(), index.len());
    let start = Instant::now();
    assert_eq!(loaded.check_orders(), 0);
    println!("orders checked in {:?}", start.elapsed());
    drop(loaded);
    // Cold: the file dropped from the system's cache before each load.
    let (mut cold, mut warm) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        drop_from_cache(&path);
        let start = Instant::now();
        let loaded = Index::load(&path).unwrap();
        cold.push(start.elapsed());
        drop(loaded);
        let start = Instant::now();
        let loaded = Index::load(&path).unwrap();
        warm.push(start.elapsed());
        drop(loaded);
    }
    cold.sort();
    warm.sort();
    if cfg!(windows) {
        // A plain read after the drop and from the cache: much slower after
        // the drop when the drop works.
        drop_from_cache(&path);
        let start = Instant::now();
        let _ = std::fs::read(&path).unwrap();
        let after_drop = start.elapsed();
        let start = Instant::now();
        let _ = std::fs::read(&path).unwrap();
        println!(
            "file read: after the drop {after_drop:?}, from the cache {:?}",
            start.elapsed()
        );
        println!(
            "load, middle of 5: cold {:?} (range {:?} to {:?}), warm {:?}",
            cold[2], cold[0], cold[4], warm[2]
        );
    } else {
        println!(
            "loads, middle of 5: {:?}, {:?} (both from the cache)",
            cold[2], warm[2]
        );
    }

    // A second drive, then rows from deep down the combined order.
    index.add_volume(info(D, r"D:\")).unwrap();
    index
        .apply(D, upserts(synthetic_entries(count / 2, 77)))
        .unwrap();
    for sort in [
        SortKey::Name,
        SortKey::Path,
        SortKey::Size,
        SortKey::Created,
        SortKey::Extension,
        SortKey::Attributes,
    ] {
        let mut req = SearchRequest::text("");
        req.sort = sort;
        let total = index.search(&req).total as u32;
        req.start = total - 100;
        req.end = total;
        let start = Instant::now();
        let rows = index.search(&req).rows.len();
        println!(
            "two drives, {rows} rows from row {} by {sort:?}: {:?}",
            req.start,
            start.elapsed()
        );
    }
}

// ---------------------------------------------------------------------------
// Added for fs-generic: lookup by folder and name, whole-folder removal,
// one-step replace, drive state.
// ---------------------------------------------------------------------------

fn index_with_lookup(entries: Vec<NewEntry>) -> Index {
    let index = index_with(entries);
    assert!(index.set_lookup(C, true));
    index
}

#[test]
fn lookup_finds_entries_by_folder_and_name() {
    let index = index_with_lookup(vec![
        folder(1, 0, "Photos"),
        folder(2, 1, "2026"),
        file(3, 2, "Beach.JPG"),
        file(4, 0, "readme.txt"),
        file(5, 2, "beach.jpg"),
        file(6, 1, "\u{C9}pi.txt"),
    ]);
    assert_eq!(index.find_child(C, 0, "Photos"), Some(1));
    assert_eq!(index.find_child(C, 0, "photos"), Some(1));
    assert_eq!(index.find_child(C, 0, "README.TXT"), Some(4));
    // Two names that differ only in case: the exact one wins.
    assert_eq!(index.find_child(C, 2, "Beach.JPG"), Some(3));
    assert_eq!(index.find_child(C, 2, "beach.jpg"), Some(5));
    assert_eq!(index.find_child(C, 1, "\u{E9}PI.txt"), Some(6));
    assert!(
        index
            .find_path(C, &["photos", "2026", "BEACH.jpg"])
            .is_some()
    );
    assert_eq!(index.find_path(C, &[]), Some(0));
    assert_eq!(index.find_path(C, &["Photos", "missing"]), None);
    assert_eq!(index.find_child(C, 4, "x"), None, "a file holds nothing");
    assert_eq!(index.find_child(C, 99, "x"), None);
    assert_eq!(index.is_folder(C, 1), Some(true));
    assert_eq!(index.is_folder(C, 4), Some(false));
    assert_eq!(index.is_folder(C, 99), None);
    assert_eq!(index.max_key(C), Some(6));
    // Without a lookup nothing is found.
    assert!(index.set_lookup(C, false));
    assert_eq!(index.find_child(C, 0, "Photos"), None);
    assert!(!index.set_lookup(D, true));
}

#[test]
fn lookup_keeps_the_two_forms_of_an_accented_name_apart() {
    let index = index_with_lookup(vec![folder(1, 0, "Reçu"), file(2, 1, "a.txt")]);
    assert_eq!(index.find_child(C, 0, "REÇU"), Some(1));
    // The other form is another name: nothing has it yet.
    assert_eq!(index.find_child(C, 0, "Rec\u{327}u"), None);
    index
        .apply(C, vec![Change::Upsert(folder(3, 0, "Rec\u{327}u"))])
        .unwrap();
    assert_eq!(index.find_child(C, 0, "reçu"), Some(1));
    assert_eq!(index.find_child(C, 0, "rec\u{327}u"), Some(3));
}

#[test]
fn lookup_follows_renames_moves_and_removals() {
    let index = index_with_lookup(vec![
        folder(1, 0, "a"),
        folder(2, 0, "b"),
        file(3, 1, "x.txt"),
    ]);
    index
        .apply(C, vec![Change::Upsert(file(3, 2, "y.txt"))])
        .unwrap();
    assert_eq!(index.find_child(C, 1, "x.txt"), None);
    assert_eq!(index.find_child(C, 2, "y.txt"), Some(3));
    index
        .apply(C, vec![Change::Upsert(folder(1, 2, "A2"))])
        .unwrap();
    assert_eq!(index.find_path(C, &["b", "a2"]), Some(1));
    index.apply(C, vec![Change::Remove { key: 3 }]).unwrap();
    assert_eq!(index.find_child(C, 2, "y.txt"), None);
}

#[test]
fn lookup_matches_a_model_after_random_batches() {
    let mut entries = synthetic_entries(4_000, 31);
    // Unique names per folder, upper and lower case aside, so the model
    // has one answer per name.
    for e in &mut entries {
        e.name = format!("{}-{}", e.key, e.name);
    }
    let index = index_with_lookup(entries.clone());
    let mut model: std::collections::HashMap<u64, NewEntry> =
        entries.into_iter().map(|e| (e.key, e)).collect();
    let mut rng = centersearch_tests::Rng::new(5);
    let folders: Vec<u64> = model.values().filter(|e| e.is_dir).map(|e| e.key).collect();
    for round in 0..30 {
        let mut batch = Vec::new();
        for _ in 0..40 {
            let keys: Vec<u64> = model.keys().copied().collect();
            let key = keys[(rng.next_u64() % keys.len() as u64) as usize];
            match rng.next_u64() % 3 {
                0 => {
                    let mut e = model[&key].clone();
                    e.name = format!("{key}-renamed{round}");
                    batch.push(Change::Upsert(e.clone()));
                    model.insert(key, e);
                }
                1 if !model[&key].is_dir => {
                    let to = folders[(rng.next_u64() % folders.len() as u64) as usize];
                    let mut e = model[&key].clone();
                    e.parent = to;
                    batch.push(Change::Upsert(e.clone()));
                    model.insert(key, e);
                }
                2 if !model[&key].is_dir => {
                    batch.push(Change::Remove { key });
                    model.remove(&key);
                }
                _ => {}
            }
        }
        index.apply(C, batch).unwrap();
    }
    for e in model.values() {
        assert_eq!(
            index.find_child(C, e.parent, &e.name.to_uppercase()),
            Some(e.key),
            "{}",
            e.name
        );
    }
}

#[test]
fn remove_tree_removes_everything_inside() {
    let index = index_with_lookup(vec![
        folder(1, 0, "top"),
        folder(2, 1, "mid"),
        file(3, 2, "deep.txt"),
        file(4, 1, "near.txt"),
        file(5, 0, "outside.txt"),
    ]);
    let report = index.apply(C, vec![Change::RemoveTree { key: 1 }]).unwrap();
    assert_eq!(report.removed, 4);
    assert_eq!(
        names(&all(&index, "", SortKey::Name, false)),
        ["outside.txt"]
    );
    // Adding the folder back brings nothing back with it.
    index
        .apply(C, vec![Change::Upsert(folder(1, 0, "top"))])
        .unwrap();
    assert_eq!(index.len(), 2);
    // A file removed as a tree is just removed.
    let report = index.apply(C, vec![Change::RemoveTree { key: 5 }]).unwrap();
    assert_eq!(report.removed, 1);
    let report = index
        .apply(C, vec![Change::RemoveTree { key: 77 }])
        .unwrap();
    assert_eq!(report.removed, 0);
}

#[test]
fn remove_tree_sees_moves_made_earlier_in_the_batch() {
    // An entry moved out of a folder, then the folder removed, in one batch.
    let index = index_with_lookup(vec![folder(1, 0, "d"), file(2, 1, "c.txt")]);
    index
        .apply(
            C,
            vec![
                Change::Upsert(file(2, 0, "c.txt")),
                Change::RemoveTree { key: 1 },
            ],
        )
        .unwrap();
    assert_eq!(names(&all(&index, "", SortKey::Name, false)), ["c.txt"]);

    // A folder added with a file and removed again in one batch leaves
    // nothing behind.
    index
        .apply(
            C,
            vec![
                Change::Upsert(folder(3, 0, "new")),
                Change::Upsert(file(4, 3, "inside.txt")),
                Change::Upsert(folder(5, 3, "sub")),
                Change::Upsert(file(6, 5, "deeper.txt")),
                Change::RemoveTree { key: 3 },
            ],
        )
        .unwrap();
    assert_eq!(names(&all(&index, "", SortKey::Name, false)), ["c.txt"]);
    assert_eq!(index.len(), 1);
}

#[test]
fn many_trees_removed_together() {
    // A deleted tree is reported folder by folder: inner ones first, then
    // the outer, all removed in one pass.
    let mut entries = vec![folder(1, 0, "node_modules"), file(2, 0, "keep.txt")];
    let mut changes = Vec::new();
    for i in 0..2_000u64 {
        let f = 10 + i * 3;
        entries.push(folder(f, 1, &format!("pkg{i}")));
        entries.push(file(f + 1, f, "index.js"));
        entries.push(file(f + 2, f, "package.json"));
        changes.push(Change::RemoveTree { key: f });
    }
    changes.push(Change::RemoveTree { key: 1 });
    let index = index_with_lookup(entries);
    let t = Instant::now();
    let report = index.apply(C, changes).unwrap();
    let took = t.elapsed();
    assert_eq!(report.removed, 1 + 2_000 * 3);
    assert_eq!(names(&all(&index, "", SortKey::Name, false)), ["keep.txt"]);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn replace_swaps_contents_and_keeps_settings() {
    let index = index_with_lookup(vec![folder(1, 0, "old"), file(2, 1, "old.txt")]);
    index.set_cursor(C, b"where".to_vec());
    index.set_state(C, VolumeState::Updating);
    let report = index
        .replace(C, vec![folder(10, 0, "new"), file(11, 10, "new.txt")])
        .unwrap();
    assert_eq!(report.added, 2);
    assert_eq!(
        names(&all(&index, "", SortKey::Path, false)),
        ["new", "new.txt"]
    );
    assert_eq!(index.cursor(C).unwrap(), b"where");
    assert_eq!(index.state(C), Some(VolumeState::Updating));
    assert_eq!(index.find_path(C, &["NEW", "new.txt"]), Some(11));
    assert_eq!(index.find_child(C, 0, "old"), None);
    assert!(index.replace(D, Vec::new()).is_none());
}

#[test]
fn state_and_lookup_survive_save_and_load() {
    let dir = test_dir("index-state");
    let path = dir.join("index.bin");
    let index = index_with_lookup(vec![folder(1, 0, "Music"), file(2, 1, "song.mp3")]);
    index.add_volume(info(D, r"D:\")).unwrap();
    index.set_state(
        C,
        VolumeState::Offline {
            last_seen: 1_764_700_000,
        },
    );
    index.set_state(D, VolumeState::Updating);
    index.save(&path).unwrap();
    let loaded = Index::load(&path).unwrap();
    assert_eq!(
        loaded.state(C),
        Some(VolumeState::Offline {
            last_seen: 1_764_700_000
        })
    );
    assert_eq!(loaded.state(D), Some(VolumeState::Updating));
    assert_eq!(loaded.find_path(C, &["music", "SONG.MP3"]), Some(2));
    // D was saved without a lookup.
    assert_eq!(loaded.find_child(D, 0, "x"), None);
    let (count, memory) = loaded.volume_stats(C).unwrap();
    assert_eq!(count, 2);
    assert!(memory > 0);
}

/// Rows as (volume, folder, name), for comparing searches.
fn row_set(r: &SearchResult) -> std::collections::BTreeSet<(VolumeId, String, String)> {
    r.rows
        .iter()
        .map(|r| (r.volume, r.folder.clone(), r.name.clone()))
        .collect()
}

/// The folder test agrees with a plain check of each entry's full path, on
/// random trees through renames, moves, removals and new folders, for three
/// volumes (the second inside the first) with Windows roots (`C:\`, a
/// folder, a network share) and with Linux roots (`/`, a folder, `/home`),
/// for folders that exist, a drive's top, a volume's root, and paths that
/// name no folder.
#[test]
fn the_folder_test_matches_a_plain_path_check() {
    folder_test_against_paths(
        '\\',
        [r"C:\", r"C:\x", r"\\nas\photos"],
        &[
            r"C:\",
            r"C:\x",
            r"C:\tax",
            r"C:\TAX\ünïcode ordner",
            r"C:\ta",
            r"C:\nosuch",
            r"D:\",
            r"\\nas",
            r"\\nas\photos",
            r"\\NAS\Photos\tax",
            r"\\nas\photo",
        ],
    );
    folder_test_against_paths(
        '/',
        ["/", "/x", "/home"],
        &[
            "/",
            "/x",
            "/tax",
            "/TAX/ünïcode ordner",
            "/ta",
            "/nosuch",
            "/home",
            "/home/tax",
            "/hom",
        ],
    );
}

fn folder_test_against_paths(sep: char, roots: [&str; 3], fixed: &[&str]) {
    let ids = [C, D, VolumeId(3)];
    let index = Index::new();
    for (id, root) in ids.iter().zip(roots) {
        index
            .add_volume(VolumeInfo {
                separator: sep,
                ..info(*id, root)
            })
            .unwrap();
    }
    let mut entries = synthetic_entries(3_000, 81);
    // Neighbours whose paths share a beginning.
    for (k, name) in [
        (90_000, "tax"),
        (90_001, "tax (old)"),
        (90_002, "taxes"),
        (90_003, "x"),
    ] {
        entries.push(folder(k, 0, name));
        entries.push(file(k + 100, k, "inside.txt"));
    }
    entries.push(folder(90_010, 90_000, "Ünïcode Ordner"));
    entries.push(file(90_011, 90_010, "deep.txt"));
    index.apply(C, upserts(entries)).unwrap();
    index
        .apply(D, upserts(synthetic_entries(1_000, 82)))
        .unwrap();
    let mut third = synthetic_entries(1_000, 83);
    third.push(folder(90_000, 0, "tax"));
    third.push(file(90_100, 90_000, "inside.txt"));
    index.apply(VolumeId(3), upserts(third)).unwrap();

    let mut seed = 11u64;
    let mut rand = move |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((seed >> 33) % n as u64) as usize
    };
    let mut next = 600_000u64;
    for round in 0..12 {
        let folders: Vec<Row> = all(&index, "", SortKey::Path, false)
            .rows
            .into_iter()
            .filter(|r| r.is_dir)
            .collect();
        // Changes on the first volume, of every kind.
        let mut changes = Vec::new();
        for _ in 0..1 + rand(3) {
            let key = 1 + rand(3_000) as u64;
            match rand(5) {
                0 => changes.push(Change::Upsert(folder(key, 0, &format!("Moved {round}")))),
                1 => changes.push(Change::Upsert(folder(
                    key,
                    1 + rand(3_000) as u64,
                    &format!("tax {round}"),
                ))),
                2 => changes.push(Change::RemoveTree { key }),
                3 => {
                    changes.push(Change::Upsert(folder(next, key, "new")));
                    changes.push(Change::Upsert(file(next + 1, next, "new.txt")));
                    next += 2;
                }
                _ => changes.push(Change::Upsert(file(
                    key,
                    1 + rand(3_000) as u64,
                    "now a file",
                ))),
            }
        }
        index.apply(C, changes).unwrap();

        let mut asked: Vec<String> = fixed.iter().map(|s| s.to_string()).collect();
        for _ in 0..8 {
            let f = &folders[rand(folders.len())];
            let mut p = f.folder.clone();
            if !p.ends_with(sep) {
                p.push(sep);
            }
            p.push_str(&f.name);
            asked.push(if rand(2) == 0 { p.to_uppercase() } else { p });
        }
        for folder_path in asked {
            let mut prefix = fold(folder_path.trim_end_matches(sep));
            prefix.push(sep as u8);
            let mut fast = SearchRequest::text("");
            fast.end = 100_000;
            fast.folders = vec![prefix.clone()];
            let test = |v: &EntryView| v.below(0);
            fast.filter = Some(&test);
            let mut slow = SearchRequest::text("");
            slow.end = 100_000;
            let check = |_: &EntryView, p: &str| {
                let p = fold(p);
                p.len() > prefix.len() && p.starts_with(&prefix)
            };
            slow.path_filter = Some(&check);
            let (f, s) = (index.search(&fast), index.search(&slow));
            assert_eq!(f.total, s.total, "round {round}, {folder_path}");
            assert_eq!(row_set(&f), row_set(&s), "round {round}, {folder_path}");
        }
    }
}

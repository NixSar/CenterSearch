//! A search over many records.

use std::sync::atomic::AtomicBool;

use crate::testing::{db, image, text};

#[test]
fn a_search_over_2_000_texts_finds_exactly_the_three_that_hold_it() {
    let db = db();
    let mut pass = db.pass();
    for n in 0..2_000 {
        pass.see(&image(&format!("/photos/{n}.png"), 1, 1)).unwrap();
    }
    assert_eq!(pass.finish(None).unwrap().added, 2_000);
    let body = "invoice 12345 straße 77 ".repeat(42);
    for n in 0..2_000u64 {
        let mut record = text("m", &body);
        if n % 700 == 5 {
            record.text.push_str("Zanzibar Quay");
        }
        db.put_text(n + 1, &record).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut found = Vec::new();
    let finished = db
        .search_text("zanzibar quay", &cancel, 2, &mut |rows| {
            found.extend(rows.into_iter().map(|hit| hit.path))
        })
        .unwrap();
    assert!(finished);
    assert_eq!(
        found,
        ["/photos/5.png", "/photos/705.png", "/photos/1405.png"]
    );
}

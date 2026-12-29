//! Damaged rows, a hostile file and calls that overlap.

use std::sync::atomic::{AtomicBool, Ordering};

use zeroize::Zeroizing;

use crate::Error;
use crate::blocks::At;
use crate::crypt::{Cost, Keys, Secret, wrap};
use crate::images::{under, vector_key};
use crate::records::{Task, VectorKind, WorkState};
use crate::store::{CATS, FILES, META, NEXT_KEY, Reads, SEARCH, TEXT, VECTORS, id_key};
use crate::testing::{self, add, db, image, pass, roots, secret, tags, text, vector};

fn damage(db: &crate::MediaDb, def: crate::store::Def, key: &[u8]) {
    let mut sealed = db.raw(def, key).unwrap();
    let last = sealed.len() - 1;
    sealed[last] ^= 1;
    db.raw_put(def, key, &sealed);
}

#[test]
fn refused_rows_of_an_unknown_image_give_nothing() {
    let db = db();
    db.raw_put(VECTORS.def, &vector_key(99, 0), &[1u8; 60]);
    assert!(db.vectors(99).unwrap().is_empty());
    assert_eq!(db.work(99, Task::Ocr).unwrap(), None);
}

#[test]
fn the_files_of_a_refused_block_are_new_at_the_next_look() {
    for unlocked_anew in [true, false] {
        let db = db();
        let images: Vec<_> = (1..=70)
            .map(|n| image(&format!("/photos/{n}.png"), n, 1))
            .collect();
        pass(&db, &images);
        for id in [5, 69] {
            db.put_text(id, &text("m", "some words")).unwrap();
            db.put_tags(id, &tags("m", &[("cat", 0.9)], "a cat"))
                .unwrap();
        }
        db.put_text(6, &text("m", &"long words ".repeat(900)))
            .unwrap();
        testing::damage(&db, &FILES, At::shared(5));
        if unlocked_anew {
            db.lock();
            assert!(db.unlock(&secret()).unwrap());
            assert_eq!(db.counts().unwrap().images, 7);
        }
        assert_eq!(db.image(5).unwrap(), None);
        // Told by the first that asks for its work.
        assert_eq!(db.work(5, Task::Ocr).unwrap(), None);
        assert_eq!(db.counts().unwrap().images, 7);
        let end = pass(&db, &images);
        assert_eq!((end.added, end.changed, end.removed), (63, 0, 0));
        // What is not in that block is as it was.
        assert_eq!(db.text(69).unwrap().unwrap().text, "some words");
        assert_eq!(db.counts().unwrap().images, 70);
        assert_eq!(db.counts().unwrap().work[0], [69, 1, 0, 0, 0, 0]);
        assert_eq!(db.search_category("cat", 0.0).unwrap().len(), 1);
        let cancel = AtomicBool::new(false);
        let mut found = 0;
        db.search_text("words", &cancel, 10, &mut |rows| found += rows.len())
            .unwrap();
        assert_eq!(found, 1);
    }
}

#[test]
fn a_refused_block_of_texts_has_its_files_read_again() {
    for tab in [&TEXT, &SEARCH] {
        for met_by in ["search", "text", "put"] {
            let db = db();
            let images: Vec<_> = (1..=70)
                .map(|n| image(&format!("/photos/{n}.png"), n, 1))
                .collect();
            pass(&db, &images);
            let long = "long words ".repeat(900);
            for id in [1, 2, 3, 65] {
                db.put_text(id, &text("m", "some words")).unwrap();
            }
            db.put_text(4, &text("m", &long)).unwrap();
            testing::damage(&db, tab, At::shared(1));
            let mut left = vec![1, 2, 3];
            match met_by {
                "search" if tab.n == SEARCH.n => {
                    let ids: Vec<_> = testing::holding(&db, "words")
                        .iter()
                        .map(|h| h.id)
                        .collect();
                    assert_eq!(ids, [4, 65]);
                }
                "put" => {
                    db.put_text(2, &text("m", "new words")).unwrap();
                    assert_eq!(db.text(2).unwrap().unwrap().text, "new words");
                    left.remove(1);
                }
                _ => assert_eq!(db.text(1).unwrap(), None),
            }
            for id in left {
                assert_eq!(db.text(id).unwrap(), None);
                let state = db.work(id, Task::Ocr).unwrap().unwrap().state;
                assert_eq!(state, WorkState::Waiting, "{id} {met_by}");
            }
            // One with a block for itself, and one of another block.
            assert_eq!(db.text(4).unwrap().unwrap().text, long);
            assert_eq!(db.text(65).unwrap().unwrap().text, "some words");
            assert_eq!(
                db.counts().unwrap().work[0][0],
                if met_by == "put" { 67 } else { 68 }
            );
        }
    }
}

#[test]
fn a_text_goes_from_a_block_of_several_to_its_own_and_back() {
    let db = db();
    let (a, b) = (add(&db, "/photos/a.png"), add(&db, "/photos/b.png"));
    db.put_text(b, &text("m", "words of b")).unwrap();
    let long = "Long words of A. ".repeat(900);
    let count = |needle: &str| testing::holding(&db, needle).len();
    for _ in 0..2 {
        for (words, needle) in [(long.as_str(), "long words"), ("Short of A", "short")] {
            db.put_text(a, &text("m", words)).unwrap();
            assert_eq!(db.text(a).unwrap().unwrap().text, words);
            assert_eq!(count(needle), 1);
            assert_eq!(count("of a"), 1);
        }
        assert_eq!(count("long words"), 0);
    }
    db.put_text(a, &text("m", &long)).unwrap();
    testing::damage(&db, &SEARCH, At::alone(a));
    assert_eq!(db.text(a).unwrap(), None);
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(a));
    db.put_text(a, &text("m", &long)).unwrap();
    db.delete_image(a).unwrap();
    assert_eq!(count("words"), 1);
    assert_eq!(db.text(b).unwrap().unwrap().text, "words of b");
    db.delete_image(b).unwrap();
    assert!(!db.holds_records().unwrap());
}

#[test]
fn a_next_image_number_at_the_end_is_refused_and_breaks_no_search() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "some words")).unwrap();
    db.raw_put(META, NEXT_KEY, &id_key(u64::MAX));
    let cancel = AtomicBool::new(false);
    let mut found = 0;
    db.search_text("some words", &cancel, 10, &mut |rows| found += rows.len())
        .unwrap();
    assert_eq!(found, 1);
    let mut seen = db.pass();
    seen.see(&image("/photos/b.png", 1, 1)).unwrap();
    assert!(matches!(seen.finish(None), Err(Error::Unreadable)));
    assert_eq!(db.id_of("/photos/b.png").unwrap(), None);
}

#[test]
fn a_new_image_gets_no_number_that_is_in_use() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    db.put_text(a, &text("m", "text of a")).unwrap();
    db.raw_put(META, NEXT_KEY, &id_key(a));
    let b = add(&db, "/photos/b.png");
    assert_ne!(a, b);
    assert_eq!(db.text(a).unwrap().unwrap().text, "text of a");
    assert_eq!(db.text(b).unwrap(), None);
}

#[test]
fn two_passes_that_overlap_keep_the_image_both_saw() {
    let db = db();
    let x = image("/photos/x.png", 1, 1);
    let mut first = db.pass();
    first.see(&x).unwrap();
    let mut second = db.pass();
    second.see(&x).unwrap();
    assert_eq!(second.finish(Some(&roots())).unwrap().added, 1);
    let id = db.id_of("/photos/x.png").unwrap().unwrap();
    db.put_text(id, &text("m", "kept")).unwrap();
    let end = first.finish(Some(&roots())).unwrap();
    assert_eq!((end.added, end.removed), (0, 0));
    assert_eq!(db.text(id).unwrap().unwrap().text, "kept");
}

#[test]
fn an_image_deleted_during_a_pass_leaves_no_rows_behind() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    let mut seen = db.pass();
    seen.see(&image("/photos/a.png", 99, 99)).unwrap();
    db.delete_image(id).unwrap();
    let end = seen.finish(None).unwrap();
    assert_eq!((end.changed, end.added), (0, 1));
    let new = db.id_of("/photos/a.png").unwrap().unwrap();
    assert_eq!(db.image(new).unwrap(), Some(image("/photos/a.png", 99, 99)));
    assert_eq!(db.counts().unwrap().images, 1);
    assert_eq!(db.counts().unwrap().work[0], [1, 0, 0, 0, 0, 0]);
}

#[test]
fn a_cost_over_the_most_is_refused_when_wrapping() {
    let data = Zeroizing::new([9u8; 32]);
    let much = Cost {
        kib: 2 * 1024 * 1024,
        passes: 1,
    };
    assert!(wrap(&Secret::password("pw"), &data, much).is_err());
    let long = Cost {
        kib: 64,
        passes: 99,
    };
    assert!(wrap(&Secret::password("pw"), &data, long).is_err());
}

#[test]
fn a_search_stops_when_the_store_is_locked() {
    let db = db();
    for n in 0..5 {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", "same words")).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut parts = 0;
    let end = db.search_text("same", &cancel, 1, &mut |_| {
        parts += 1;
        db.lock();
    });
    assert!(matches!(end, Err(Error::Locked)));
    assert_eq!(parts, 1);
}

#[test]
fn a_refused_search_or_category_row_sets_its_work_waiting() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    db.put_text(a, &text("m", "words of a")).unwrap();
    db.put_text(b, &text("m", "words of b")).unwrap();
    db.put_tags(b, &tags("m", &[("cat", 0.9)], "a cat"))
        .unwrap();
    testing::damage(&db, &SEARCH, At::shared(a));
    let cancel = AtomicBool::new(false);
    let mut found = Vec::new();
    db.search_text("words of", &cancel, 10, &mut |rows| found.extend(rows))
        .unwrap();
    // Both texts are in the block; the description is not.
    assert!(found.is_empty());
    assert_eq!(
        db.work(a, Task::Ocr).unwrap().unwrap().state,
        WorkState::Waiting
    );
    assert_eq!(db.text(a).unwrap(), None);

    let key = db.reader().unwrap().keys(CATS.def).unwrap().remove(0);
    damage(&db, CATS.def, &key);
    assert!(db.search_category("cat", 0.0).unwrap().is_empty());
    assert_eq!(
        db.work(b, Task::Tag).unwrap().unwrap().state,
        WorkState::Waiting
    );
    assert_eq!(db.tags(b).unwrap(), None);
}

#[test]
fn a_refused_vector_met_while_storing_sets_its_work_waiting() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_vectors(id, VectorKind::Face, "m", &[vector(VectorKind::Face, 0.1)])
        .unwrap();
    damage(&db, VECTORS.def, &vector_key(id, 0));
    db.put_vectors(
        id,
        VectorKind::Image,
        "m",
        &[vector(VectorKind::Image, 0.2)],
    )
    .unwrap();
    assert_eq!(db.vectors(id).unwrap().len(), 1);
    assert_eq!(
        db.work(id, Task::Faces).unwrap().unwrap().state,
        WorkState::Waiting
    );
}

#[test]
fn the_same_record_is_sealed_differently_after_a_new_start() {
    let first = Keys::new(Zeroizing::new([1; 32]));
    let second = Keys::new(Zeroizing::new([1; 32]));
    let a = first.seal(3, b"id", b"same").unwrap();
    let b = second.seal(3, b"id", b"same").unwrap();
    assert_ne!(a, b);
    assert_eq!(second.open(3, b"id", &a).unwrap().as_slice(), b"same");
}

#[test]
fn a_shared_search_comes_in_parts_and_stops_when_cancelled() {
    let db = db();
    let images: Vec<_> = (0..5_000)
        .map(|n| image(&format!("/photos/{n}.png"), 1, 1))
        .collect();
    assert_eq!(pass(&db, &images).added, 5_000);
    for id in (1..=5_000u64).step_by(500) {
        db.put_text(id, &text("m", "same words")).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut parts = Vec::new();
    let finished = db
        .search_text("same", &cancel, 4, &mut |rows| parts.push(rows.len()))
        .unwrap();
    assert!(finished);
    assert_eq!(parts, [4, 4, 2]);
    let mut parts = 0;
    let finished = db
        .search_text("same", &cancel, 1, &mut |_| {
            parts += 1;
            cancel.store(true, Ordering::Relaxed);
        })
        .unwrap();
    assert!(!finished);
    assert_eq!(parts, 1);
}

#[test]
fn a_folder_holds_what_is_below_it_only() {
    assert!(under("/photos/a.png", "/photos"));
    assert!(under("/photos/x/a.png", "/photos/"));
    assert!(!under("/photos2/a.png", "/photos"));
    assert!(!under("/photos", "/photos"));
    assert!(under("/a.png", "/"));
    assert_eq!(under(r"C:\Photos\a.png", r"c:\photos"), cfg!(windows));
    assert_eq!(under(r"C:\Photos\a.png", r"C:\Photos\"), cfg!(windows));
    let db = db();
    let a = add(&db, "/photos/x/a.png");
    assert_eq!(db.delete_under("/photos/x/", &[]).unwrap(), 1);
    assert_eq!(db.image(a).unwrap(), None);
}

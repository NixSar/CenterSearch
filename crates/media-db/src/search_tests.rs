use std::sync::atomic::{AtomicBool, Ordering};

use crate::testing::{self, add, db, tags, text};
use crate::{Error, Hit, MediaDb, fold_text, normalize};

fn find(db: &MediaDb, needle: &str) -> Vec<String> {
    let cancel = AtomicBool::new(false);
    let mut out = Vec::new();
    let finished = db
        .search_text(needle, &cancel, 2, &mut |rows: Vec<Hit>| {
            assert!(!rows.is_empty() && rows.len() <= 2);
            out.extend(rows.into_iter().map(|hit| hit.path));
        })
        .unwrap();
    assert!(finished);
    out.sort();
    out
}

#[test]
fn text_is_found_in_any_letter_case_in_text_and_description() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    let c = add(&db, "/photos/c.png");
    db.put_text(a, &text("m", "Invoice NUMBER 42")).unwrap();
    db.put_tags(b, &tags("m", &[("paper", 0.5)], "An invoice on a desk"))
        .unwrap();
    db.put_text(c, &text("m", "ÄRGER im Büro")).unwrap();
    db.put_tags(c, &tags("m", &[], "nothing of it")).unwrap();
    assert_eq!(find(&db, "invoice"), ["/photos/a.png", "/photos/b.png"]);
    assert_eq!(find(&db, "INVOICE"), ["/photos/a.png", "/photos/b.png"]);
    assert_eq!(find(&db, "number 42"), ["/photos/a.png"]);
    assert_eq!(find(&db, "ärger"), ["/photos/c.png"]);
    assert_eq!(find(&db, "BÜRO"), ["/photos/c.png"]);
    assert!(find(&db, "absent").is_empty());
    // An image found in its text and in its description is one row.
    db.put_tags(a, &tags("m", &[], "invoice")).unwrap();
    assert_eq!(find(&db, "invoice"), ["/photos/a.png", "/photos/b.png"]);
    // A replaced text is no longer found.
    db.put_text(a, &text("m", "other words")).unwrap();
    assert!(find(&db, "number 42").is_empty());
}

#[test]
fn two_characters_find_nothing() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    db.put_text(a, &text("m", "abc éé")).unwrap();
    assert!(find(&db, "ab").is_empty());
    assert!(find(&db, "éé").is_empty());
    assert!(find(&db, "").is_empty());
    assert_eq!(find(&db, "abc"), ["/photos/a.png"]);
}

#[test]
fn rows_come_in_parts() {
    let db = db();
    for n in 0..5 {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", "same words")).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut parts = Vec::new();
    db.search_text("same", &cancel, 2, &mut |rows| parts.push(rows.len()))
        .unwrap();
    assert_eq!(parts, [2, 2, 1]);
}

#[test]
fn a_cancelled_search_stops() {
    let db = db();
    for n in 0..5 {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", "same words")).unwrap();
    }
    let cancel = AtomicBool::new(true);
    let finished = db
        .search_text("same", &cancel, 1, &mut |_| panic!("a row after cancel"))
        .unwrap();
    assert!(!finished);
    // Cancelled from a part: no part follows.
    let cancel = AtomicBool::new(false);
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
fn a_category_search_is_ordered_by_score_and_leaves_out_lower_scores() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    let c = add(&db, "/photos/c.png");
    let d = add(&db, "/photos/d.png");
    db.put_tags(a, &tags("m", &[("cat", 0.5), ("dog", 0.9)], ""))
        .unwrap();
    db.put_tags(b, &tags("m", &[("Cat", 0.9)], "")).unwrap();
    db.put_tags(c, &tags("m", &[("cat", 0.2)], "")).unwrap();
    db.put_tags(d, &tags("m", &[("catalog", 0.8)], "")).unwrap();
    let rows = db.search_category("CAT", 0.3).unwrap();
    let got: Vec<(&str, f32)> = rows
        .iter()
        .map(|(hit, s)| (hit.path.as_str(), *s))
        .collect();
    assert_eq!(got, [("/photos/b.png", 0.9), ("/photos/a.png", 0.5)]);
    assert_eq!(rows[0].0.id, b);
    assert_eq!(db.search_category("cat", 0.0).unwrap().len(), 3);
    assert!(db.search_category("bird", 0.0).unwrap().is_empty());
    // Replaced categories are no longer found.
    db.put_tags(b, &tags("m", &[("dog", 0.1)], "")).unwrap();
    assert_eq!(db.search_category("cat", 0.3).unwrap().len(), 1);
    assert_eq!(db.search_category("dog", 0.0).unwrap().len(), 2);
}

#[test]
fn text_is_folded_to_small_letters_without_accents_and_single_spaces() {
    assert_eq!(fold_text("  Reçu  no.\r\n\t2048 "), "recu no. 2048");
    assert_eq!(fold_text("ČŘŽŠĎ čřžšď"), "crzsd crzsd");
    assert_eq!(
        fold_text("Ärger Öl Über Señor café"),
        "arger ol uber senor cafe"
    );
    assert_eq!(fold_text("Ελληνικά Άλφα"), "ελληνικα αλφα");
    assert_eq!(fold_text("Ёлка ёж"), "елка еж");
    assert_eq!(fold_text("中文 한국어"), "中文 한국어");
    assert_eq!(normalize("Reçu\n2048", true, true), "Reçu 2048");
    assert_eq!(normalize("Reçu", true, false), "Recu");
    assert_eq!(normalize("Reçu", false, true), "reçu");
}

#[test]
fn candidates_are_the_images_whose_folded_text_passes() {
    let db = testing::db();
    let a = testing::add(&db, "/p/a.png");
    let b = testing::add(&db, "/p/b.png");
    let c = testing::add(&db, "/p/c.png");
    db.put_text(a, &testing::text("m", "Reçu no. 2048\nde février"))
        .unwrap();
    db.put_text(b, &testing::text("m", "Invoice 2048")).unwrap();
    // A description is no text of the file.
    db.put_tags(c, &testing::tags("m", &[], "recu on a table"))
        .unwrap();
    let cancel = AtomicBool::new(false);
    let found = |needle: &str| {
        let hits = testing::holding(&db, needle);
        hits.into_iter().map(|h| h.path).collect::<Vec<_>>()
    };
    assert_eq!(found("recu"), ["/p/a.png"]);
    assert_eq!(found("2048 de"), ["/p/a.png"]);
    assert_eq!(found("2048"), ["/p/a.png", "/p/b.png"]);
    assert!(found("Reçu").is_empty(), "the copy is folded");
    cancel.store(true, Ordering::Relaxed);
    assert!(db.find_texts(&[], &cancel).unwrap().is_none());
    db.lock();
    assert!(matches!(
        db.find_texts(&[], &AtomicBool::new(false)),
        Err(Error::Locked)
    ));
}

#[test]
fn accents_of_every_latin_and_greek_letter_are_left_out() {
    let bare = |text: &str| normalize(text, false, false);
    assert_eq!(bare("Việt Nam, Đà Nẵng, Ế Ư ơ"), "viet nam, da nang, e u o");
    assert_eq!(bare("Ǎ ȧ ǿ Ẅ ẞ æ"), "a a o w ß æ");
    assert_eq!(bare("ἄνθρωπος"), "ανθρωπος");
    assert_eq!(bare("йод Їжак"), "йод їжак", "letters of their own");
    assert_eq!(normalize("Việt", false, true), "việt");
    let db = db();
    let a = add(&db, "/docs/a.pdf");
    let stored = "Tiếng Việt, ĐẾN Đà Nẵng";
    db.put_text(a, &text("m", stored)).unwrap();
    for indexed in [false, true] {
        for needle in ["viet", "tieng viet", "den da nang"] {
            assert_eq!(testing::holding(&db, needle).len(), 1, "{needle}");
        }
        assert_eq!(db.text(a).unwrap().unwrap().text, stored);
        if !indexed {
            while db.index_words(&|| true).unwrap() {}
        }
    }
}

#[test]
fn an_accent_stored_as_its_own_character_is_part_of_its_letter() {
    // "c" and a cedilla, "i" and a breve.
    assert_eq!(fold_text("rec\u{327}u"), "recu");
    assert_eq!(normalize("Rec\u{327}u", true, true), "Reçu");
    assert_eq!(normalize("Rec\u{327}u", false, true), "reçu");
    assert_eq!(fold_text("и\u{306}од"), "йод");
    // No single character holds this letter with its accent.
    assert_eq!(fold_text("x\u{30C}y"), "xy");
    let db = db();
    let a = add(&db, "/docs/a.pdf");
    db.put_text(a, &text("m", "Rec\u{327}u no. 2048")).unwrap();
    assert_eq!(db.text(a).unwrap().unwrap().text, "Reçu no. 2048");
    assert_eq!(find(&db, "recu"), ["/docs/a.pdf"]);
    assert_eq!(find(&db, "rec\u{327}u"), ["/docs/a.pdf"]);
}

#[test]
fn text_in_any_alphabet_is_found() {
    let db = db();
    let texts = [
        ("Счёт на оплату № 2048", "счет"),
        ("Ελληνικό τιμολόγιο", "τιμολογιο"),
        ("חשבונית מספר 2048", "חשבונית"),
        ("فاتورة رقم ٢٠٤٨", "فاتورة"),
        ("हिन्दी चालान २०४८", "चालान"),
        ("ใบเสร็จรับเงิน 2048", "ใบเสร็จ"),
        ("中文发票 2048", "中文发"),
        ("日本語ガイド ひらがな", "ガイド"),
        ("한국어 영수증", "영수증"),
        ("カ\u{3099}ソリン代", "ガソリン"),
        (
            "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF} 문서",
            "한글 문",
        ),
    ];
    for (n, (whole, _)) in texts.iter().enumerate() {
        let id = add(&db, &format!("/{n}.pdf"));
        db.put_text(id, &text("m", whole)).unwrap();
    }
    for (n, (_, part)) in texts.iter().enumerate() {
        assert_eq!(find(&db, part), [format!("/{n}.pdf")], "{part}");
    }
}

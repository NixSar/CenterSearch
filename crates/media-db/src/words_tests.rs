use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::PassEnd;
use crate::store::{FILE, META, Started};
use crate::testing::{QUICK, add, db, holding, image, secret, text};
use crate::{ImageId, Task, WorkState, fold_text};

/// Numbers that look like chance and are the same in every run.
struct Chance(u64);

impl Chance {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) as usize % n
    }

    fn text(&mut self, words: usize) -> String {
        const PARTS: [&str; 24] = [
            "in",
            "voice",
            "Reçu",
            "20",
            "48",
            "ab",
            "a",
            "é",
            "Straße",
            "λόγος",
            "дом",
            "日本",
            "語",
            "本",
            "カタ",
            "ไทย",
            "देवनागरी",
            "a\u{327}",
            "Ω",
            "x",
            "zz",
            "Q7",
            "ﬁ",
            "🙂",
        ];
        const BETWEEN: [&str; 8] = [" ", " ", " ", "\n", "-", ".", ", ", "_"];
        let mut out = String::new();
        for _ in 0..words {
            for _ in 0..1 + self.below(3) {
                out += PARTS[self.below(PARTS.len())];
            }
            // Now and then a word longer than is kept as one.
            if self.below(40) == 0 {
                for _ in 0..90 {
                    out += PARTS[self.below(6)];
                }
            }
            out += BETWEEN[self.below(BETWEEN.len())];
        }
        out
    }

    /// A piece of a folded text, or something found in few.
    fn needle(&mut self, texts: &[String]) -> String {
        let folded = fold_text(&texts[self.below(texts.len())]);
        let chars: Vec<char> = folded.chars().collect();
        let long = [2, 4, 9, 30, 70][self.below(5)];
        let from = self.below(chars.len().max(1));
        chars.iter().skip(from).take(1 + self.below(long)).collect()
    }
}

fn piece(folded: &str) -> Wanted {
    Wanted {
        folded: folded.into(),
        plain: true,
        ..Wanted::default()
    }
}

fn ids(db: &MediaDb, wanted: &[Vec<Wanted>]) -> Vec<ImageId> {
    let hits = db.find_texts(wanted, &AtomicBool::new(false));
    hits.unwrap().unwrap().iter().map(|h| h.id).collect()
}

/// The folded text of every file that has one.
fn folded(db: &MediaDb, all: &[ImageId]) -> Vec<(ImageId, String)> {
    let mut texts = db.texts().unwrap();
    let of = |id: &ImageId| {
        let text = fold_text(&texts.text(*id).unwrap()?.text);
        (!text.trim().is_empty()).then_some((*id, text))
    };
    all.iter().filter_map(of).collect()
}

/// What looking at every text finds.
fn plainly(texts: &[(ImageId, String)], wanted: &[Vec<Wanted>]) -> Vec<ImageId> {
    let of = TextOf {
        ocr: true,
        document: false,
    };
    let holds = |text: &str| {
        wanted
            .iter()
            .all(|group| group.iter().any(|w| w.may_be_in(text, of)))
    };
    let found = texts.iter().filter(|(_, text)| holds(text));
    found.map(|(id, _)| *id).collect()
}

fn index_all(db: &MediaDb) {
    while db.index_words(&|| true).unwrap() {}
    assert!(!db.index_due());
}

#[test]
fn the_index_finds_what_looking_at_every_text_finds() {
    let db = db();
    let mut chance = Chance(7);
    let mut all: Vec<ImageId> = Vec::new();
    let mut texts = Vec::new();
    for n in 0..150 {
        let id = add(&db, &format!("/photos/{n}.png"));
        let words = [0, 3, 40, 300][chance.below(4)];
        texts.push(chance.text(words));
        db.put_text(id, &text("m", &texts[n])).unwrap();
        all.push(id);
    }
    let check = |chance: &mut Chance, texts: &[String], when: &str| {
        let stored = folded(&db, &all);
        for _ in 0..150 {
            let wanted: Vec<Vec<Wanted>> = (0..1 + chance.below(3))
                .map(|_| {
                    let one = |chance: &mut Chance| Wanted {
                        negate: chance.below(4) == 0,
                        plain: chance.below(3) != 0,
                        any: chance.below(12) == 0,
                        ..piece(&chance.needle(texts))
                    };
                    (0..1 + chance.below(2)).map(|_| one(chance)).collect()
                })
                .collect();
            let expected = plainly(&stored, &wanted);
            assert_eq!(ids(&db, &wanted), expected, "{when}: {wanted:?}");
        }
    };
    check(&mut chance, &texts, "nothing indexed");
    index_all(&db);
    assert_eq!(db.indexed().unwrap().1, 0);
    check(&mut chance, &texts, "all indexed");
    // Each round makes a part; more and more are merged.
    for round in 0..12 {
        for _ in 0..12 {
            let n = chance.below(all.len());
            match chance.below(5) {
                0 => db.delete_image(all[n]).unwrap(),
                _ if db.image(all[n]).unwrap().is_some() => {
                    texts[n] = chance.text(60);
                    db.put_text(all[n], &text("m", &texts[n])).unwrap();
                }
                _ => {}
            }
        }
        if round % 3 == 0 {
            check(&mut chance, &texts, "changed");
        }
        index_all(&db);
        assert!(db.indexed().unwrap().2 <= MERGED);
    }
    check(&mut chance, &texts, "merged");
    db.lock();
    assert!(db.unlock(&secret()).unwrap());
    assert!(!db.index_due());
    check(&mut chance, &texts, "unlocked again");
}

#[test]
fn a_text_that_changes_while_it_is_indexed_is_found_as_it_is_now() {
    let db = db();
    let ids: Vec<ImageId> = (0..3)
        .map(|n| add(&db, &format!("/photos/{n}.png")))
        .collect();
    for id in &ids {
        db.put_text(*id, &text("m", "former words")).unwrap();
    }
    let first = Cell::new(true);
    let change = || {
        if first.replace(false) {
            db.put_text(ids[0], &text("m", "present words")).unwrap();
            db.delete_image(ids[1]).unwrap();
        }
        true
    };
    assert!(db.index_words(&change).unwrap());
    for _ in 0..2 {
        let found = |needle| {
            holding(&db, needle)
                .iter()
                .map(|h| h.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(found("former"), [ids[2]]);
        assert_eq!(found("present"), [ids[0]]);
        assert_eq!(found("words"), [ids[0], ids[2]]);
        index_all(&db);
    }
}

#[test]
fn a_store_that_is_emptied_or_locked_while_it_is_indexed_keeps_no_words() {
    for emptied in [true, false] {
        let db = db();
        let id = add(&db, "/photos/a.png");
        db.put_text(id, &text("m", "some words")).unwrap();
        let cut = || {
            if emptied {
                db.delete_all().unwrap();
            } else {
                db.lock();
                assert!(db.unlock(&secret()).unwrap());
            }
            true
        };
        assert!(matches!(db.index_words(&cut), Err(Error::Stopped)));
        assert_eq!(db.indexed().unwrap().2, 0);
        assert_eq!(holding(&db, "words").len(), usize::from(!emptied));
        index_all(&db);
        assert_eq!(holding(&db, "words").len(), usize::from(!emptied));
    }
}

#[test]
fn a_run_that_is_told_to_stop_changes_nothing() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "some words")).unwrap();
    assert!(matches!(db.index_words(&|| false), Err(Error::Stopped)));
    assert!(db.index_due());
    index_all(&db);
    assert_eq!(holding(&db, "word").len(), 1);
}

fn damage_word(db: &MediaDb, tab: &Tab) {
    let key = db.reader().unwrap().keys(tab.def).unwrap()[0].clone();
    let mut sealed = db.raw(tab.def, &key).unwrap();
    sealed[30] ^= 1;
    db.raw_put(tab.def, &key, &sealed);
}

#[test]
fn a_damaged_index_is_made_again_and_hides_no_text() {
    for tab in [&WORDS, &FOUND, &PARTS, &LIVE] {
        let db = db();
        for n in 0..3 {
            let id = add(&db, &format!("/photos/{n}.png"));
            db.put_text(id, &text("m", "some words")).unwrap();
        }
        index_all(&db);
        damage_word(&db, tab);
        if [PARTS.n, LIVE.n].contains(&tab.n) {
            db.lock();
            assert!(db.unlock(&secret()).unwrap());
        }
        assert_eq!(holding(&db, "word").len(), 3, "table {}", tab.n);
        assert!(db.index_due());
        index_all(&db);
        assert_eq!(db.indexed().unwrap(), (3, 0, 1));
        assert_eq!(holding(&db, "word").len(), 3);
    }
}

#[test]
fn a_damaged_part_met_by_a_merge_is_made_again() {
    let db = db();
    for n in 0..MERGED {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", "some words")).unwrap();
        assert!(db.index_words(&|| true).unwrap());
    }
    damage_word(&db, &WORDS);
    index_all(&db);
    assert_eq!(holding(&db, "word").len(), MERGED);
}

#[test]
fn what_was_merged_or_left_unfinished_is_removed() {
    let db = db();
    for n in 0..MERGED {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", &format!("word{n} same")))
            .unwrap();
        assert!(db.index_words(&|| true).unwrap());
    }
    index_all(&db);
    // As a part that was cut short leaves it.
    let left = [&block_at(77, 0).key()[..], &[0, 0]].concat();
    db.raw_put(WORDS.def, &left, &[1; 50]);
    db.lock();
    assert!(db.unlock(&secret()).unwrap());
    let id = add(&db, "/photos/new.png");
    db.put_text(id, &text("m", "other")).unwrap();
    index_all(&db);
    let parts = |tab: &Tab| {
        let keys = db.reader().unwrap().keys(tab.def).unwrap();
        let mut parts: Vec<u64> = keys
            .iter()
            .map(|k| At::of_key(k).unwrap().group >> 24)
            .collect();
        parts.dedup();
        parts.len()
    };
    assert_eq!((parts(&WORDS), parts(&FOUND)), (2, 2));
    assert_eq!(holding(&db, "word").len(), MERGED);
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("centersearch-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_store_of_format_3_goes_on_with_all_its_texts() {
    let folder = Folder::new("format-3");
    {
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        db.init(&secret(), QUICK).unwrap();
        for n in 0..100 {
            let id = add(&db, &format!("/photos/{n}.png"));
            let long = "Some long words. ".repeat(if n == 7 { 400 } else { 1 });
            db.put_text(id, &text("m", &long)).unwrap();
        }
        db.raw_put(META, b"format", &3u32.to_be_bytes());
        let tx = db.unforced_tx().unwrap();
        for def in [WORDS.def, FOUND.def, PARTS.def, LIVE.def, WAITS] {
            tx.delete_table(def).unwrap();
        }
        tx.commit().unwrap();
    }
    for _ in 0..2 {
        let (db, started) = MediaDb::open(&folder.0).unwrap();
        assert_eq!(started, Started::Existing);
        assert!(!db.to_convert());
        assert!(db.unlock(&secret()).unwrap());
        assert_eq!(db.counts().unwrap().work[0], [0, 100, 0, 0, 0, 0]);
        assert_eq!(holding(&db, "long word").len(), 100);
        index_all(&db);
        assert_eq!(db.indexed().unwrap(), (100, 0, 1));
        assert_eq!(holding(&db, "long word").len(), 100);
    }
}

#[test]
fn a_store_of_format_4_gets_its_words_anew() {
    let folder = Folder::new("format-4");
    {
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        db.init(&secret(), QUICK).unwrap();
        for n in 0..100 {
            let id = add(&db, &format!("/photos/{n}.png"));
            db.put_text(id, &text("m", "Tiếng Việt")).unwrap();
        }
        index_all(&db);
        assert_eq!(db.indexed().unwrap(), (100, 0, 1));
        db.raw_put(META, b"format", &4u32.to_be_bytes());
    }
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(!db.to_convert());
    assert!(db.unlock(&secret()).unwrap());
    // Those that wait are counted in whole groups.
    assert_eq!(db.indexed().unwrap(), (0, 128, 0));
    for _ in 0..2 {
        assert_eq!(holding(&db, "tieng viet").len(), 100);
        index_all(&db);
    }
    assert_eq!(db.indexed().unwrap(), (100, 0, 1));
}

/// Files that could not be opened are told apart, and PDFs that were read
/// in part are read to their end: both wait again, once.
#[test]
fn a_store_of_format_5_has_files_not_opened_and_short_pdfs_wait_again() {
    let folder = Folder::new("format-5");
    let max = core_protocol::message::MAX_WORK_TEXT;
    let (unopened, damaged, short, full, sheet);
    {
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        db.init(&secret(), QUICK).unwrap();
        unopened = add(&db, "/photos/a.png");
        db.failed(unopened, Task::Ocr, "cannot be opened").unwrap();
        db.failed(unopened, Task::Ocr, "cannot be opened").unwrap();
        damaged = add(&db, "/photos/b.png");
        db.failed(damaged, Task::Ocr, "damaged").unwrap();
        short = look(&db, "/docs/c.PDF", 1, false);
        db.put_read_text(short, &text("m", "first pages"), Task::Ocr, true)
            .unwrap();
        full = look(&db, "/docs/d.pdf", 1, true);
        let long = text("m", &"word ".repeat(max / 5));
        db.put_read_text(full, &long, Task::Text, true).unwrap();
        sheet = look(&db, "/docs/e.xlsx", 1, true);
        db.put_read_text(sheet, &text("m", "rows"), Task::Text, true)
            .unwrap();
        db.raw_put(META, b"format", &5u32.to_be_bytes());
    }
    for first in [true, false] {
        let (db, started) = MediaDb::open(&folder.0).unwrap();
        assert_eq!(started, Started::Existing);
        assert!(!db.to_convert());
        assert!(db.unlock(&secret()).unwrap());
        let format = db.raw(META, b"format").unwrap();
        assert_eq!(format, crate::FORMAT.to_be_bytes());
        let stands = |id, task| {
            let work = db.work(id, task).unwrap().unwrap();
            (work.state, work.tries)
        };
        let waits = (WorkState::Waiting, 0);
        assert_eq!(stands(damaged, Task::Ocr), (WorkState::Failed, 1));
        assert_eq!(stands(full, Task::Text), (WorkState::Done, 0));
        assert_eq!(stands(sheet, Task::Text), (WorkState::Done, 0));
        assert_eq!(db.text(short).unwrap().unwrap().text, "first pages");
        assert_eq!(holding(&db, "first pages").len(), 1);
        if first {
            assert_eq!(stands(unopened, Task::Ocr), waits);
            assert_eq!(stands(short, Task::Ocr), waits);
            db.failed(unopened, Task::Ocr, "cannot be opened").unwrap();
            db.put_read_text(short, &text("m", "first pages"), Task::Ocr, true)
                .unwrap();
        } else {
            assert_eq!(stands(unopened, Task::Ocr), (WorkState::Failed, 1));
            assert_eq!(stands(short, Task::Ocr), (WorkState::Done, 0));
        }
    }
}

#[test]
fn no_word_is_readable_in_the_file() {
    let folder = Folder::new("words-sealed");
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    db.init(&secret(), QUICK).unwrap();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "zanzibar quay")).unwrap();
    index_all(&db);
    db.flush().unwrap();
    drop(db);
    let bytes = fs::read(folder.0.join(FILE)).unwrap();
    for word in [&b"zanzibar"[..], b"quay"] {
        assert!(!bytes.windows(word.len()).any(|w| w == word));
    }
}

fn look(db: &MediaDb, path: &str, modified: i64, documents: bool) -> ImageId {
    let mut pass = db.pass();
    let image = image(path, 10, modified);
    if documents {
        pass.see_document(&image).unwrap();
    } else {
        pass.see(&image).unwrap();
    }
    pass.finish(None).unwrap();
    db.id_of(path).unwrap().unwrap()
}

fn of_document(text: &str) -> Wanted {
    Wanted {
        document: true,
        ..piece(text)
    }
}

#[test]
fn the_text_of_a_document_is_that_of_a_pdf_too_whatever_read_it() {
    let db = db();
    let word = look(&db, "/docs/a.docx", 1, true);
    let scan = look(&db, "/docs/b.PDF", 1, false);
    let photo = look(&db, "/docs/c.png", 1, false);
    db.put_read_text(word, &text("docs", "report"), Task::Text, false)
        .unwrap();
    for id in [scan, photo] {
        db.put_text(id, &text("ocr", "report")).unwrap();
    }
    let not = Wanted {
        negate: true,
        ..of_document("report")
    };
    for _ in 0..2 {
        assert_eq!(ids(&db, &[vec![of_document("report")]]), [word, scan]);
        assert_eq!(ids(&db, &[vec![not.clone()]]), [photo]);
        index_all(&db);
        db.lock();
        assert!(db.unlock(&secret()).unwrap());
    }
}

#[test]
fn a_document_waits_for_its_own_kind_of_work() {
    let db = db();
    let a = look(&db, "/docs/a.docx", 1, true);
    let b = look(&db, "/docs/b.png", 1, false);
    assert_eq!(db.next(Task::Text, None).unwrap(), Some(a));
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(b));
    assert_eq!(db.next(Task::Ocr, Some(b)).unwrap(), None);
    // Pictures alone are put into categories.
    assert_eq!(db.next(Task::Tag, None).unwrap(), Some(b));
    db.put_read_text(a, &text("docs", "Annual report"), Task::Text, true)
        .unwrap();
    db.put_text(b, &text("ocr", "Report on paper")).unwrap();
    let counts = db.counts().unwrap();
    assert_eq!(
        (counts.images, counts.work[0], counts.work[3]),
        (2, [0, 1, 0, 0, 0, 0], [0, 1, 0, 0, 0, 0])
    );
    assert_eq!(counts.cut, [0, 0, 0, 1]);
    let of_ocr = Wanted {
        ocr: true,
        ..piece("report")
    };
    let not = Wanted {
        negate: true,
        ..of_ocr.clone()
    };
    for _ in 0..2 {
        let hits = holding(&db, "report");
        let hits: Vec<_> = hits.iter().map(|h| (h.id, h.of.ocr, h.cut)).collect();
        assert_eq!(hits, [(a, false, true), (b, true, false)]);
        assert_eq!(ids(&db, &[vec![of_ocr.clone()]]), [b]);
        assert_eq!(ids(&db, &[vec![not.clone()]]), [a]);
        assert_eq!(ids(&db, &[vec![of_document("report")]]), [a]);
        index_all(&db);
        db.lock();
        assert!(db.unlock(&secret()).unwrap());
    }
    // Its text is read anew by another version of the plugin only.
    assert_eq!(db.requeue_other(Task::Text, "docs").unwrap(), 0);
    assert_eq!(db.requeue_other(Task::Text, "docs 2").unwrap(), 1);
    db.put_read_text(a, &text("docs 2", "Annual report"), Task::Text, false)
        .unwrap();
    assert!(!holding(&db, "annual")[0].cut);
}

#[test]
fn a_pdf_is_read_by_ocr_or_as_a_document_never_by_both() {
    let db = db();
    let state = |id| db.work(id, Task::Ocr).unwrap().unwrap().state;
    let pdf = look(&db, "/docs/a.pdf", 1, true);
    db.put_read_text(pdf, &text("docs", "Annual report"), Task::Text, false)
        .unwrap();
    assert_eq!(look(&db, "/docs/a.pdf", 1, true), pdf);
    assert_eq!(state(pdf), WorkState::Done);
    // OCR is there now: it reads it, and its text stays until then.
    look(&db, "/docs/a.pdf", 1, false);
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(pdf));
    assert_eq!(db.next(Task::Text, None).unwrap(), None);
    assert_eq!(holding(&db, "annual").len(), 1);
    db.put_text(pdf, &text("ocr", "Annual report, scanned"))
        .unwrap();
    // Without OCR again what it read stays.
    look(&db, "/docs/a.pdf", 1, true);
    assert_eq!(state(pdf), WorkState::Done);
    assert!(holding(&db, "scanned")[0].of.ocr);
    // Once it changes it is read as a document.
    look(&db, "/docs/a.pdf", 2, true);
    assert_eq!(db.next(Task::Text, None).unwrap(), Some(pdf));
}

/// Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed_of_the_index() {
    let folder = Folder::new("words-speed");
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    db.init(&secret(), QUICK).unwrap();
    let mut chance = Chance(3);
    let vocabulary: Vec<String> = (0..200_000)
        .map(|_| {
            let letters = 3 + chance.below(8);
            (0..letters)
                .map(|_| char::from(b'a' + chance.below(26) as u8))
                .collect()
        })
        .collect();
    let mut bytes = 0;
    let begun = std::time::Instant::now();
    for n in 0..5_000 {
        let id = add(&db, &format!("/docs/{n}.docx"));
        let mut words = String::new();
        for _ in 0..8_000 {
            // Few words are frequent, most are rare.
            let most = 1 + chance.below(vocabulary.len());
            words += &vocabulary[chance.below(most)];
            words.push(' ');
        }
        bytes += words.len();
        db.put_text(id, &text("m", &words)).unwrap();
    }
    db.flush().unwrap();
    let size = || fs::metadata(folder.0.join(FILE)).unwrap().len() >> 20;
    db.tidy(&|| true).unwrap();
    println!(
        "{} MB of text stored in {:?}, {} MB",
        bytes >> 20,
        begun.elapsed(),
        size()
    );
    let begun = std::time::Instant::now();
    while db.index_words(&|| true).unwrap() {}
    println!(
        "indexed in {:?}, {:?}",
        begun.elapsed(),
        db.indexed().unwrap()
    );
    db.flush().unwrap();
    db.tidy(&|| true).unwrap();
    println!("{} MB with the index", size());
    let two = format!("{} {}", vocabulary[9], vocabulary[11]);
    for needle in ["abc", vocabulary[5].as_str(), "qqqqqq", "e", &two] {
        let begun = std::time::Instant::now();
        let found = holding(&db, needle).len();
        println!("{needle:?}: {found} in {:?}", begun.elapsed());
    }
}

#[test]
fn files_of_a_reader_that_is_off_stay_as_they_are() {
    let db = db();
    let document = look(&db, "/docs/a.docx", 1, true);
    look(&db, "/docs/b.png", 1, false);
    let folders = ["/docs".to_owned()];
    let mut pass = db.pass();
    pass.leave(Task::Text);
    assert_eq!(pass.finish(Some(&folders)).unwrap().removed, 1);
    assert_eq!(db.id_of("/docs/a.docx").unwrap(), Some(document));
    assert_eq!(db.id_of("/docs/b.png").unwrap(), None);
}

#[test]
fn a_file_still_being_changed_waits_and_keeps_what_is_known() {
    let db = db();
    let known = look(&db, "/docs/a.docx", 1, true);
    let record = text("docs", "Annual report");
    db.put_read_text(known, &record, Task::Text, false).unwrap();
    let mut pass = db.pass();
    pass.wait("/docs/a.docx").unwrap();
    pass.wait("/docs/new.docx").unwrap();
    let end = pass.finish(Some(&["/docs".to_owned()])).unwrap();
    assert_eq!(end, PassEnd::default());
    assert_eq!(db.text(known).unwrap().unwrap().text, "Annual report");
    assert_eq!(db.id_of("/docs/new.docx").unwrap(), None);
}

#[test]
fn text_of_a_reader_that_no_longer_has_the_file_is_not_stored() {
    let db = db();
    let id = look(&db, "/docs/a.pdf", 1, true);
    look(&db, "/docs/a.pdf", 1, false);
    let late = text("docs", "Annual report");
    db.put_read_text(id, &late, Task::Text, true).unwrap();
    assert_eq!(db.text(id).unwrap(), None);
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(id));
    assert_eq!(db.counts().unwrap().cut, [0; 4]);
}

#[test]
fn a_part_being_written_stops_when_the_store_is_emptied() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "some words")).unwrap();
    let (view, n) = db.begin_part().unwrap();
    let mut making = Making::new(&db, view.keys.clone(), n);
    drop(view);
    making.push("some", &[1]).unwrap();
    making.ready.push(std::mem::take(&mut making.now));
    making.write().unwrap();
    db.delete_all().unwrap();
    making.push("words", &[1]).unwrap();
    assert!(matches!(making.end(), Err(Error::Stopped)));
    assert!(db.reader().unwrap().keys(WORDS.def).unwrap().is_empty());
}

#[test]
fn a_part_takes_no_more_text_than_a_batch_and_the_rest_waits() {
    let db = db();
    let long = "many words here ".repeat(9 * 1024 * 1024 / 16);
    let mut all = Vec::new();
    for n in 0..4 {
        let id = add(&db, &format!("/photos/{n}.png"));
        db.put_text(id, &text("m", &long)).unwrap();
        all.push(id);
    }
    assert!(db.index_words(&|| true).unwrap());
    assert_eq!(db.indexed().unwrap(), (2, 2, 1));
    assert_eq!(ids(&db, &[vec![piece("many words")]]), all);
    index_all(&db);
    assert_eq!(db.indexed().unwrap().1, 0);
    assert_eq!(ids(&db, &[vec![piece("many words")]]), all);
}

#[test]
fn the_words_of_a_lone_file_go_with_it() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "some words")).unwrap();
    index_all(&db);
    crate::testing::pass(&db, &[]);
    assert!(db.index_due());
    index_all(&db);
    assert!(db.reader().unwrap().keys(WORDS.def).unwrap().is_empty());
}

#[test]
fn a_text_is_known_by_who_read_it_until_another_has() {
    let db = db();
    let a = look(&db, "/photos/a.pdf", 1, true);
    db.put_read_text(a, &text("docs", "annual report"), Task::Text, false)
        .unwrap();
    let by_ocr = [vec![Wanted {
        ocr: true,
        ..piece("annual")
    }]];
    for indexed in [false, true] {
        if indexed {
            index_all(&db);
        }
        // OCR is to read it now.
        look(&db, "/photos/a.pdf", 1, false);
        assert!(ids(&db, &by_ocr).is_empty());
        assert_eq!(ids(&db, &[vec![piece("annual")]]), [a]);
    }
    db.put_read_text(a, &text("ocr", "annual report"), Task::Ocr, false)
        .unwrap();
    assert_eq!(ids(&db, &by_ocr), [a]);
    index_all(&db);
    // Changed, and to be read as a document now.
    look(&db, "/photos/a.pdf", 2, true);
    db.lock();
    assert!(db.unlock(&secret()).unwrap());
    let hits = db.find_texts(&by_ocr, &AtomicBool::new(false));
    let hits = hits.unwrap().unwrap();
    assert_eq!(hits.len(), usize::from(db.text(a).unwrap().is_some()));
    assert!(hits.iter().all(|hit| hit.of.ocr));
}

#[test]
fn a_text_that_grows_when_it_is_composed_is_cut() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    let max = core_protocol::message::MAX_WORK_TEXT;
    let long = "\u{95C}".repeat(max / 3);
    db.put_read_text(id, &text("m", &long), Task::Ocr, false)
        .unwrap();
    assert!(db.text(id).unwrap().unwrap().text.len() <= max);
    let hits = db.find_texts(&[vec![piece("\u{921}")]], &AtomicBool::new(false));
    assert!(hits.unwrap().unwrap()[0].cut);
}

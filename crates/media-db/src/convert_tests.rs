use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use super::*;
use crate::crypt::{self, Secret};
use crate::records::{Image, Line, VectorKind, Work, WorkState};
use crate::store::{CLEAN_NOW_KEY, CLEANED_KEY, FILE, FORMAT, Started, TEXT, Tab, del, now};
use crate::testing::{QUICK, image, secret, tags, vector};

const NAMES: Def = redb::TableDefinition::new("names");

#[derive(Serialize)]
struct OldBox {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    text: String,
    confidence: f32,
}

/// A folder of its own, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("centersearch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes a store as format 2 had it.
struct OldStore {
    db: Database,
    keys: Keys,
}

impl OldStore {
    fn new(db: Database, composed: bool) -> Self {
        let data = crypt::random_key().unwrap();
        let head = crypt::wrap(&secret(), &data, QUICK).unwrap();
        let old = Self {
            db,
            keys: Keys::new(data),
        };
        old.row(META, b"format", &2u32.to_be_bytes());
        old.row(META, HEAD_KEY, &postcard::to_stdvec(&head).unwrap());
        if composed {
            old.row(META, old::TEXTS_KEY, &[1]);
        }
        old
    }

    fn row(&self, def: Def, key: &[u8], value: &[u8]) {
        let tx = self.db.begin_write().unwrap();
        put(&tx, def, key, value).unwrap();
        tx.commit().unwrap();
    }

    fn sealed(&self, tab: &Tab, key: &[u8], value: &impl Serialize) {
        let plain = postcard::to_stdvec(value).unwrap();
        self.row(tab.def, key, &self.keys.seal(tab.n, key, &plain).unwrap());
    }

    fn file(&self, id: u64, image: &Image, ocr: &Work, text: Option<(&str, &[&str])>) {
        self.row(PATHS, &self.keys.tag(1, image.path.as_bytes()), &id_key(id));
        self.row(NAMES, &[7; 40], &[]);
        self.sealed(&old::IMAGES, &id_key(id), image);
        for (n, work) in [ocr, &Work::waiting(), &Work::waiting()].iter().enumerate() {
            let key = [&id_key(id)[..], &[n as u8]].concat();
            self.sealed(&old::WORK, &key, work);
        }
        let Some((text, lines)) = text else { return };
        let boxes: Vec<OldBox> = lines
            .iter()
            .map(|line| OldBox {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.04,
                text: (*line).into(),
                confidence: 0.9,
            })
            .collect();
        self.sealed(&old::TEXT, &id_key(id), &("ocr-1", text, boxes));
        let key = [&id_key(id)[..], &[0]].concat();
        self.sealed(&old::SEARCH, &key, &"copy");
    }
}

fn done() -> Work {
    Work {
        state: WorkState::Done,
        tries: 1,
        model: "ocr-1".into(),
        reason: String::new(),
    }
}

fn failed() -> Work {
    Work {
        state: WorkState::Failed,
        tries: 3,
        model: String::new(),
        reason: "The file is damaged.".into(),
    }
}

const LONG: usize = 900;

/// Six files, one with tags and vectors, one refused.
fn fill(old: &OldStore) {
    let long = "Long Text. ".repeat(LONG);
    old.file(
        1,
        &image("/photos/a.png", 10, 20),
        &done(),
        Some(("Invoice 2048\nReçu", &["Invoice 2048", "Reçu"])),
    );
    old.file(2, &image("/photos/b.png", 11, 21), &failed(), None);
    old.file(
        3,
        &image("/docs/c.pdf", 12, 22),
        &done(),
        Some((&long, &[])),
    );
    old.file(70, &image("/photos/d.png", 13, 23), &Work::waiting(), None);
    old.file(
        71,
        &image("/photos/e.png", 14, 24),
        &done(),
        Some(("damaged", &[])),
    );
    old.row(old::TEXT.def, &id_key(71), &[9; 80]);
    old.file(72, &image("/photos/f.png", 15, 25), &done(), None);
    old.row(old::IMAGES.def, &id_key(72), &[9; 80]);
    old.sealed(
        &TAGS,
        &id_key(1),
        &tags("tagger", &[("cat", 0.5)], "A Sofa"),
    );
    let key = [&old.keys.tag(3, b"cat")[..], &id_key(1)].concat();
    let score = old.keys.seal(CATS.n, &key, &0.5f32.to_be_bytes()).unwrap();
    old.row(CATS.def, &key, &score);
    let key = [&id_key(1)[..], &[0]].concat();
    old.sealed(&VECTORS, &key, &vector(VectorKind::Image, 0.5));
    old.row(META, NEXT_KEY, &id_key(73));
}

fn old_file(folder: &Folder, composed: bool) {
    let db = Database::create(folder.0.join(FILE)).unwrap();
    fill(&OldStore::new(db, composed));
}

fn found(db: &MediaDb, needle: &str) -> usize {
    let mut found = 0;
    db.search_text(needle, &AtomicBool::new(false), 10, &mut |rows| {
        found += rows.len();
    })
    .unwrap();
    found
}

/// Everything `fill` wrote is there.
fn check(db: &MediaDb) {
    let id = |path: &str| db.id_of(path).unwrap();
    assert_eq!(id("/photos/a.png"), Some(1));
    assert_eq!(db.image(1).unwrap(), Some(image("/photos/a.png", 10, 20)));
    let text = db.text(1).unwrap().unwrap();
    assert_eq!(
        (text.model.as_str(), text.text.as_str()),
        ("ocr-1", "Invoice 2048\nReçu")
    );
    let lines: Vec<&str> = text.boxes.iter().map(|b| b.text.as_str()).collect();
    assert_eq!(lines, ["Invoice 2048", "Reçu"]);
    let Line { x, height, .. } = text.boxes[1];
    assert!((x - 0.1).abs() < 0.001 && (height - 0.04).abs() < 0.001);
    let ocr = |id| db.work(id, Task::Ocr).unwrap().unwrap();
    assert_eq!((ocr(1), ocr(2)), (done(), failed()));
    assert_eq!(
        db.text(3).unwrap().unwrap().text,
        "Long Text. ".repeat(LONG)
    );
    assert_eq!(ocr(70), Work::waiting());
    // A refused text is read again; a refused file is not known.
    assert_eq!(ocr(71).state, WorkState::Waiting);
    assert_eq!(db.text(71).unwrap(), None);
    assert_eq!(id("/photos/f.png"), None);
    assert_eq!(db.counts().unwrap().images, 5);
    assert_eq!(found(db, "recu"), 1);
    assert_eq!(found(db, "long text"), 1);
    assert_eq!(found(db, "sofa"), 1);
    assert_eq!(db.search_category("cat", 0.4).unwrap().len(), 1);
    assert_eq!(db.vectors(1).unwrap(), [vector(VectorKind::Image, 0.5)]);
}

#[test]
fn a_store_of_format_2_is_converted_once_unlocked() {
    let folder = Folder::new("convert");
    old_file(&folder, true);
    let (db, started) = MediaDb::open(&folder.0).unwrap();
    assert_eq!(started, Started::Existing);
    assert!(db.holds_records().unwrap());
    assert!(!db.to_convert());
    assert!(matches!(db.convert(&|_, _| true), Err(Error::Locked)));
    // A wrong password does not begin it.
    assert!(!db.unlock(&Secret::password("wrong")).unwrap());
    assert!(!db.to_convert());
    assert!(db.unlock(&secret()).unwrap());
    assert!(db.to_convert() && db.locked());
    let last = Cell::new(0);
    db.convert(&|done, total| {
        assert!(done >= last.get() && done <= total);
        last.set(done);
        true
    })
    .unwrap();
    assert!(!db.to_convert() && !db.locked());
    check(&db);
    assert_eq!(db.work(3, Task::Ocr).unwrap().unwrap(), done());
    assert!(!new_path(&folder.0.join(FILE)).exists());
    // A new file gets a number no other had.
    let mut pass = db.pass();
    pass.see(&image("/photos/new.png", 1, 1)).unwrap();
    pass.finish(None).unwrap();
    assert_eq!(db.id_of("/photos/new.png").unwrap(), Some(73));
    db.delete_image(73).unwrap();
    drop(db);

    let (db, started) = MediaDb::open(&folder.0).unwrap();
    assert_eq!(started, Started::Existing);
    assert!(db.unlock(&secret()).unwrap());
    assert!(!db.to_convert());
    check(&db);
    assert_eq!(
        db.reader().unwrap().get(META, b"format").unwrap().unwrap(),
        FORMAT.to_be_bytes()
    );
}

#[test]
fn a_pdf_that_was_not_stored_composed_is_read_once_more() {
    let folder = Folder::new("convert-pdf");
    old_file(&folder, false);
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(db.unlock(&secret()).unwrap());
    db.convert(&|_, _| true).unwrap();
    check(&db);
    let state = |id| db.work(id, Task::Ocr).unwrap().unwrap().state;
    assert_eq!((state(1), state(3)), (WorkState::Done, WorkState::Waiting));
}

#[test]
fn a_conversion_that_ends_early_leaves_the_old_file() {
    let folder = Folder::new("convert-stop");
    old_file(&folder, true);
    let left = new_path(&folder.0.join(FILE));
    let steps = {
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        assert!(db.unlock(&secret()).unwrap());
        // Ended while copying, and while looking at the copy.
        for most in 0..2 {
            let step = Cell::new(0);
            let end = db.convert(&|_, _| {
                step.set(step.get() + 1);
                step.get() <= most
            });
            assert!(matches!(end, Err(Error::Stopped)), "{most}");
            assert!(!left.exists());
            assert!(db.to_convert());
        }
        // Locked meanwhile.
        let end = db.convert(&|_, _| {
            db.lock();
            true
        });
        assert!(matches!(end, Err(Error::Stopped)));
        assert!(!db.to_convert());
        2
    };
    assert_eq!(steps, 2);
    // The computer stopped in the middle: half a file is left.
    fs::write(&left, b"half a file").unwrap();
    let (db, started) = MediaDb::open(&folder.0).unwrap();
    assert_eq!(started, Started::Existing);
    assert!(!left.exists());
    assert!(db.unlock(&secret()).unwrap());
    db.convert(&|_, _| true).unwrap();
    check(&db);
}

#[test]
fn a_full_drive_is_told_and_harms_nothing() {
    let memory = Database::builder()
        .create_with_backend(redb::backends::InMemoryBackend::new())
        .unwrap();
    let old = OldStore::new(memory, true);
    fill(&old);
    let full = Arc::new(AtomicBool::new(false));
    let to = MediaDb::in_memory_until(full.clone()).unwrap();
    let end = copy(&old.db, &to, &old.keys, &|_, _| {
        full.store(true, Ordering::Relaxed);
        true
    })
    .unwrap_err();
    assert!(end.is_full(), "{end:?}");
    assert!(end.is_store());
    assert!(!Error::Io(io::Error::other("something else")).is_full());
    let to = MediaDb::in_memory().unwrap();
    copy(&old.db, &to, &old.keys, &|_, _| true).unwrap();
    to.open_with(old.keys.data()).unwrap();
    check(&to);
}

#[test]
fn an_old_store_is_emptied_without_its_conversion() {
    for (reset, protection) in [(false, true), (true, false)] {
        let folder = Folder::new("convert-delete");
        old_file(&folder, true);
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        assert!(db.unlock(&secret()).unwrap());
        if reset {
            db.reset().unwrap();
        } else {
            db.delete_all().unwrap();
        }
        assert!(!db.holds_records().unwrap() && !db.to_convert());
        assert_eq!(db.protection().unwrap().is_some(), protection);
        if protection {
            assert!(db.unlock(&secret()).unwrap());
            assert!(!db.locked());
            assert_eq!(db.counts().unwrap().images, 0);
        }
    }
}

#[test]
fn an_old_file_without_a_key_is_replaced() {
    let folder = Folder::new("convert-empty");
    {
        let db = Database::create(folder.0.join(FILE)).unwrap();
        let tx = db.begin_write().unwrap();
        put(&tx, META, b"format", &2u32.to_be_bytes()).unwrap();
        tx.commit().unwrap();
    }
    let (db, started) = MediaDb::open(&folder.0).unwrap();
    assert_eq!(started, Started::Existing);
    db.init(&secret(), QUICK).unwrap();
    assert!(!db.locked());
}

#[test]
fn a_file_that_grew_is_cleaned_up_and_keeps_everything() {
    let folder = Folder::new("tidy");
    let path = folder.0.join(FILE);
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    db.init(&secret(), QUICK).unwrap();
    let mut pass = db.pass();
    for n in 1..=1500 {
        pass.see(&image(&format!("/photos/{n}.png"), n, 1)).unwrap();
    }
    pass.finish(None).unwrap();
    let words = |id: u64| format!("Words {} of {id} ", id * 7919).repeat(20);
    for id in 1..=1500 {
        db.put_text(id, &crate::testing::text("m", &words(id)))
            .unwrap();
    }
    let before = fs::metadata(&path).unwrap().len();
    {
        // Not while it is read.
        let _reading = db.texts().unwrap();
        assert!(!db.tidy(&|| true).unwrap());
    }
    assert!(db.tidy(&|| true).unwrap(), "{before}");
    let after = fs::metadata(&path).unwrap().len();
    assert!(after * 2 < before, "{before} {after}");
    // Whether there is room is not asked while nothing is due.
    assert!(!db.tidy(&|| unreachable!()).unwrap());
    for id in 1..=1500 {
        assert_eq!(db.text(id).unwrap().unwrap().text, words(id));
    }
    // Half of the files gone, and then all.
    for left in [750, 0] {
        let before = fs::metadata(&path).unwrap().len();
        if left == 0 {
            db.delete_all().unwrap();
        } else {
            for id in left + 1..=1500 {
                db.delete_image(id).unwrap();
            }
        }
        // Emptied, it was cleaned up already.
        assert_eq!(db.tidy(&|| true).unwrap(), left > 0);
        assert!(!db.tidy(&|| true).unwrap());
        assert!(fs::metadata(&path).unwrap().len() < before, "{left}");
        assert_eq!(db.counts().unwrap().images, left);
    }
}

const DAY: u64 = 24 * 60 * 60;

/// Whether the file on the drive holds these bytes.
fn on_the_drive(folder: &Folder, bytes: &[u8]) -> bool {
    let file = fs::read(folder.0.join(FILE)).unwrap();
    file.windows(bytes.len()).any(|part| part == bytes)
}

/// The wrapped key as the file holds it.
fn wrapped(db: &MediaDb) -> Vec<u8> {
    db.raw(META, HEAD_KEY).unwrap()
}

/// The text block the first files share, as the file holds it.
fn block(db: &MediaDb) -> Vec<u8> {
    let at = crate::blocks::At::shared(1);
    db.raw(TEXT.def, &[&at.key()[..], &[0, 0]].concat())
        .unwrap()
}

/// A store of three files with their texts, and their numbers. The file has
/// free room before them, so that what they leave is not written over by
/// the next change.
fn three(folder: &Folder) -> (MediaDb, Vec<u64>) {
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    db.init(&secret(), QUICK).unwrap();
    // Its size is known from here on.
    db.tidy(&|| true).unwrap();
    let filler = |change: &dyn Fn(&redb::WriteTransaction, &[u8])| {
        let tx = db.unforced_tx().unwrap();
        for n in 0..150u8 {
            change(&tx, &[n; 40]);
        }
        tx.commit().unwrap();
        db.flush().unwrap();
    };
    filler(&|tx, key| put(tx, CATS.def, key, &[7; 2000]).unwrap());
    db.rewrap(&secret(), QUICK).unwrap();
    let ids: Vec<u64> = (1..=3)
        .map(|n| crate::testing::add(&db, &format!("/photos/{n}.png")))
        .collect();
    for id in &ids {
        db.put_text(*id, &crate::testing::text("m", &format!("text {id}")))
            .unwrap();
    }
    db.flush().unwrap();
    filler(&|tx, key| del(tx, CATS.def, key).unwrap());
    // The secret was set twice, which is no reason to clean up here.
    let tx = db.unforced_tx().unwrap();
    del(&tx, META, CLEAN_NOW_KEY).unwrap();
    tx.commit().unwrap();
    db.flush().unwrap();
    (db, ids)
}

fn holds_texts(db: &MediaDb, ids: &[u64]) {
    assert_eq!(db.counts().unwrap().images, ids.len() as u64);
    for id in ids {
        assert_eq!(db.text(*id).unwrap().unwrap().text, format!("text {id}"));
    }
}

#[test]
fn an_earlier_password_leaves_the_file_at_once() {
    let folder = Folder::new("clean-password");
    let (db, ids) = three(&folder);
    let mut earlier = vec![wrapped(&db)];
    // The next changes write over some of them, not all.
    for n in 0..20 {
        db.rewrap(&Secret::password(&format!("{n}")), QUICK)
            .unwrap();
        earlier.push(wrapped(&db));
    }
    let left = || earlier.iter().any(|key| on_the_drive(&folder, key));
    db.rewrap(&Secret::password("new"), QUICK).unwrap();
    let next = wrapped(&db);
    drop(db);
    assert!(left());
    // The computer stopped before it was cleaned up; it is locked now.
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(db.locked() && db.clean_now());
    assert!(db.tidy(&|| true).unwrap());
    assert!(!db.clean_now() && !db.tidy(&|| true).unwrap());
    drop(db);
    assert!(!left());
    assert!(on_the_drive(&folder, &next));
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(!db.unlock(&secret()).unwrap());
    assert!(db.unlock(&Secret::password("new")).unwrap());
    holds_texts(&db, &ids);
    // It takes records as before.
    let more = crate::testing::add(&db, "/photos/more.png");
    drop(db);
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(db.unlock(&Secret::password("new")).unwrap());
    assert_eq!(db.id_of("/photos/more.png").unwrap(), Some(more));
}

#[test]
fn a_deleted_text_leaves_the_file_within_a_week() {
    let folder = Folder::new("clean-deleted");
    let (db, ids) = three(&folder);
    // More files, so that the few deleted are no reason by themselves.
    for n in 10..30 {
        crate::testing::add(&db, &format!("/photos/{n}.png"));
    }
    // A long text fills many pages, of which the next changes write over
    // a few.
    let long: String = (1..8000u32)
        .map(|n| format!("{:x} ", n.wrapping_mul(2_654_435_761)))
        .collect();
    db.put_text(ids[0], &crate::testing::text("m", &long))
        .unwrap();
    let at = crate::blocks::At::alone(ids[0]);
    let pieces: Vec<Vec<u8>> = (0..20u8)
        .map(|n| [&at.key()[..], &[0, n]].concat())
        .map(|key| db.raw(crate::store::SEARCH.def, &key).unwrap())
        .collect();
    let left = || pieces.iter().any(|piece| on_the_drive(&folder, piece));
    db.delete_image(ids[0]).unwrap();
    assert!(!db.clean_now());
    assert!(!db.tidy_at(now() + 6 * DAY, &|| true).unwrap());
    // What is to leave is known after a restart too.
    drop(db);
    assert!(left());
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    let then = now() + 8 * DAY;
    assert!(db.tidy_at(then, &|| true).unwrap());
    drop(db);
    assert!(!left());
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(db.unlock(&secret()).unwrap());
    // Nothing was deleted since.
    assert!(!db.tidy_at(then + 8 * DAY, &|| true).unwrap());
    assert_eq!(db.counts().unwrap().images, 22);
    assert_eq!(
        db.text(ids[1]).unwrap().unwrap().text,
        format!("text {}", ids[1])
    );
}

#[test]
fn deleting_everything_empties_the_file_at_once() {
    for reset in [false, true] {
        let folder = Folder::new("clean-all");
        let (db, _) = three(&folder);
        let (records, key) = (block(&db), wrapped(&db));
        if reset {
            db.lock();
            db.reset().unwrap();
        } else {
            db.delete_all().unwrap();
        }
        assert!(!db.clean_now(), "{reset}");
        assert!(!db.holds_records().unwrap());
        drop(db);
        assert!(!on_the_drive(&folder, &records), "{reset}");
        assert_eq!(on_the_drive(&folder, &key), !reset);
        let (db, _) = MediaDb::open(&folder.0).unwrap();
        if reset {
            db.init(&secret(), QUICK).unwrap();
        } else {
            assert!(db.unlock(&secret()).unwrap());
        }
        crate::testing::add(&db, "/photos/1.png");
        assert_eq!(db.counts().unwrap().images, 1);
    }
}

#[test]
fn a_clean_up_that_ends_early_leaves_the_file_whole() {
    let folder = Folder::new("clean-stop");
    let (db, ids) = three(&folder);
    let new = new_path(&folder.0.join(FILE));
    db.rewrap(&Secret::password("new"), QUICK).unwrap();
    let whole = || {
        assert!(!new.is_file() && db.clean_now());
        holds_texts(&db, &ids);
    };
    // The service stops.
    assert!(matches!(db.tidy(&|| false), Err(Error::Stopped)));
    whole();
    // The password is changed once more meanwhile.
    let changed = Cell::new(false);
    let end = db.tidy(&|| {
        if !changed.replace(true) {
            db.rewrap(&Secret::password("newer"), QUICK).unwrap();
        }
        true
    });
    assert!(matches!(end, Err(Error::Stopped)));
    whole();
    assert!(db.check(&Secret::password("newer")).unwrap());
    // The new file cannot be made.
    fs::create_dir(&new).unwrap();
    assert!(db.tidy(&|| true).is_err());
    whole();
    fs::remove_dir(&new).unwrap();
    // Something reads the file all the time.
    let reading = db.texts().unwrap();
    assert!(!db.tidy(&|| true).unwrap());
    drop(reading);
    whole();
    assert!(db.tidy(&|| true).unwrap() && !db.clean_now());
    assert!(db.check(&Secret::password("newer")).unwrap());
    holds_texts(&db, &ids);
}

#[test]
fn a_file_that_was_never_cleaned_this_way_is_cleaned_once() {
    let folder = Folder::new("clean-first");
    let (db, ids) = three(&folder);
    assert!(!db.tidy(&|| true).unwrap());
    let tx = db.unforced_tx().unwrap();
    del(&tx, META, CLEANED_KEY).unwrap();
    tx.commit().unwrap();
    assert!(db.tidy(&|| true).unwrap());
    assert!(!db.tidy(&|| true).unwrap());
    holds_texts(&db, &ids);
}

/// Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed_of_a_conversion() {
    let folder = Folder::new("convert-speed");
    let count = 20_000;
    let old_db = Database::create(folder.0.join(FILE)).unwrap();
    let old = OldStore::new(old_db, true);
    let words = [
        "invoice", "total", "street", "garden", "holiday", "Número", "Straße", "receipt",
    ];
    {
        let mut tx = old.db.begin_write().unwrap();
        tx.set_durability(redb::Durability::Eventual);
        let sealed = |tab: &Tab, key: &[u8], plain: Vec<u8>| {
            let value = old.keys.seal(tab.n, key, &plain).unwrap();
            put(&tx, tab.def, key, &value).unwrap();
        };
        let mut n = 7u64;
        for id in 1..=count {
            let lines: Vec<String> = (0..12)
                .map(|_| {
                    let mut line = String::new();
                    for _ in 0..6 {
                        n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        let word = words[(n >> 40) as usize % 8];
                        line += &format!("{word} {} ", (n >> 20) % 1000);
                    }
                    line
                })
                .collect();
            let text = lines.join("\n");
            let boxes: Vec<_> = lines
                .iter()
                .map(|l| (0.1f32, 0.2f32, 0.3f32, 0.04f32, l, 0.9f32))
                .collect();
            let image = image(&format!("/photos/{}/{id}.jpg", id / 500), id, 1);
            let key = id_key(id);
            put(&tx, PATHS, &old.keys.tag(1, image.path.as_bytes()), &key).unwrap();
            sealed(&old::IMAGES, &key, postcard::to_stdvec(&image).unwrap());
            for task in 0..3u8 {
                let key = [&key[..], &[task]].concat();
                let work = if task == 0 { done() } else { Work::waiting() };
                sealed(&old::WORK, &key, postcard::to_stdvec(&work).unwrap());
            }
            let copy = crate::search::fold_text(&text).to_string();
            sealed(
                &old::TEXT,
                &key,
                postcard::to_stdvec(&("ocr-1", &text, boxes)).unwrap(),
            );
            sealed(&old::SEARCH, &[&key[..], &[0]].concat(), copy.into_bytes());
        }
        put(&tx, META, NEXT_KEY, &id_key(count + 1)).unwrap();
        tx.commit().unwrap();
    }
    drop(old);
    let size = || fs::metadata(folder.0.join(FILE)).unwrap().len() / 1024 / 1024;
    let before = size();
    let (db, _) = MediaDb::open(&folder.0).unwrap();
    assert!(db.unlock(&secret()).unwrap());
    let begun = std::time::Instant::now();
    db.convert(&|_, _| true).unwrap();
    let took = begun.elapsed();
    let begun = std::time::Instant::now();
    assert_eq!(db.counts().unwrap().work[0], [0, count, 0, 0, 0, 0]);
    let hits = crate::testing::holding(&db, "numero 1");
    println!(
        "{count} files: {before} MB before, {} MB after, converted in {took:?}; {} found in {:?}",
        size(),
        hits.len(),
        begun.elapsed()
    );
}

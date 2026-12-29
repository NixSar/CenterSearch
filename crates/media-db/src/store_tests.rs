use zeroize::Zeroizing;

use super::*;
use crate::records::Task;
use crate::testing::{QUICK, add, db, secret, text};

#[test]
fn a_new_store_has_no_key_and_is_locked() {
    let db = MediaDb::in_memory().unwrap();
    assert!(db.locked());
    assert_eq!(db.protection().unwrap(), None);
    assert!(matches!(db.unlock(&secret()), Err(Error::Refused(_))));
    db.init(&secret(), QUICK).unwrap();
    assert!(!db.locked());
    assert_eq!(db.protection().unwrap(), Some(Kind::Store));
    assert!(matches!(db.init(&secret(), QUICK), Err(Error::Refused(_))));
}

#[test]
fn a_locked_store_reads_stores_and_finds_nothing() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "hello world")).unwrap();
    db.lock();
    assert!(db.locked());
    assert!(matches!(db.text(id), Err(Error::Locked)));
    assert!(matches!(db.image(id), Err(Error::Locked)));
    assert!(matches!(db.id_of("/photos/a.png"), Err(Error::Locked)));
    assert!(matches!(
        db.put_text(id, &text("m", "x")),
        Err(Error::Locked)
    ));
    assert!(matches!(db.work(id, Task::Ocr), Err(Error::Locked)));
    assert!(matches!(db.next(Task::Ocr, None), Err(Error::Locked)));
    assert!(matches!(db.counts(), Err(Error::Locked)));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    assert!(matches!(
        db.search_text("hello", &cancel, 10, &mut |_| panic!("a row")),
        Err(Error::Locked)
    ));
    assert!(matches!(db.search_category("cat", 0.0), Err(Error::Locked)));
    let mut pass = db.pass();
    assert!(matches!(
        pass.see(&crate::testing::image("/photos/b.png", 1, 1)),
        Err(Error::Locked)
    ));
}

#[test]
fn whether_anything_is_stored_is_told_while_locked_too() {
    let db = db();
    assert!(!db.holds_records().unwrap());
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "hello")).unwrap();
    assert!(db.holds_records().unwrap());
    db.lock();
    assert!(db.holds_records().unwrap());
    db.delete_all().unwrap();
    assert!(!db.holds_records().unwrap());
}

#[test]
fn the_right_secret_unlocks_and_the_wrong_one_does_not() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "hello world")).unwrap();
    db.failed(id, Task::Tag, "no").unwrap();
    db.lock();
    assert!(!db.unlock(&Secret::store(Zeroizing::new([8; 32]))).unwrap());
    assert!(!db.unlock(&Secret::password("pw")).unwrap());
    assert!(db.locked());
    assert!(db.unlock(&secret()).unwrap());
    assert_eq!(db.text(id).unwrap().unwrap().text, "hello world");
    // The waiting list and the counts are there again.
    let counts = db.counts().unwrap();
    assert_eq!(counts.images, 1);
    assert_eq!(counts.work[0], [0, 1, 0, 0, 0, 0]);
    assert_eq!(counts.work[1], [0, 0, 1, 0, 0, 0]);
    assert_eq!(counts.work[2], [1, 0, 0, 0, 0, 0]);
    assert_eq!(db.next(Task::Faces, None).unwrap(), Some(id));
}

#[test]
fn another_secret_keeps_every_record_and_the_old_one_no_longer_opens() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "hello world")).unwrap();
    let key = [&At::shared(id).key()[..], &[0, 0]].concat();
    let before = db.raw(TEXT.def, &key).unwrap();
    let file = vec![5u8; 64];
    for new in [
        Secret::password("pw"),
        Secret::key_file(&file).unwrap(),
        Secret::both("pw", &file).unwrap(),
    ] {
        db.rewrap(&new, QUICK).unwrap();
        assert_eq!(db.protection().unwrap(), Some(new.kind()));
        db.lock();
        assert!(!db.unlock(&secret()).unwrap());
        assert!(db.unlock(&new).unwrap());
        assert_eq!(db.text(id).unwrap().unwrap().text, "hello world");
    }
    // No record was written again.
    assert_eq!(db.raw(TEXT.def, &key).unwrap(), before);
    db.lock();
    assert!(matches!(db.rewrap(&secret(), QUICK), Err(Error::Locked)));
}

#[test]
fn delete_all_keeps_the_key_and_reset_does_not() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    db.put_text(id, &text("m", "hello")).unwrap();
    db.delete_all().unwrap();
    assert_eq!(db.counts().unwrap(), crate::Counts::default());
    assert_eq!(db.id_of("/photos/a.png").unwrap(), None);
    assert_eq!(db.text(id).unwrap(), None);
    assert_eq!(db.protection().unwrap(), Some(Kind::Store));
    let again = add(&db, "/photos/a.png");
    db.lock();
    // Deleting works while locked: a lost password is no way to keep it.
    db.delete_all().unwrap();
    assert!(db.unlock(&secret()).unwrap());
    assert_eq!(db.image(again).unwrap(), None);
    db.reset().unwrap();
    assert!(db.locked());
    assert_eq!(db.protection().unwrap(), None);
    db.init(&Secret::password("new"), QUICK).unwrap();
    assert_eq!(db.protection().unwrap(), Some(Kind::Password));
}

#[test]
fn a_secret_is_checked_without_unlocking_or_locking() {
    let db = db();
    assert!(db.check(&secret()).unwrap());
    assert!(!db.check(&Secret::password("pw")).unwrap());
    assert!(!db.locked());
    db.lock();
    assert!(db.check(&secret()).unwrap());
    assert!(db.locked());
    assert!(!MediaDb::in_memory().unwrap().check(&secret()).unwrap());
}

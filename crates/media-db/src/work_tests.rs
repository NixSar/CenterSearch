use crate::records::{Task, WorkState};
use crate::testing::{add, db, secret, text};
use crate::{Counts, Error, MediaDb};

#[test]
fn a_new_image_waits_for_every_kind_of_work() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    for task in Task::ALL {
        let work = db.work(id, task).unwrap().unwrap();
        assert_eq!((work.state, work.tries), (WorkState::Waiting, 0));
    }
    assert_eq!(db.work(id + 1, Task::Ocr).unwrap(), None);
}

#[test]
fn the_waiting_images_come_in_order() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    let c = add(&db, "/photos/c.png");
    assert!(a < b && b < c);
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(a));
    assert_eq!(db.next(Task::Ocr, Some(a)).unwrap(), Some(b));
    db.put_text(b, &text("m", "done")).unwrap();
    assert_eq!(db.next(Task::Ocr, Some(a)).unwrap(), Some(c));
    assert_eq!(db.next(Task::Ocr, Some(c)).unwrap(), None);
    assert_eq!(db.next(Task::Ocr, Some(u64::MAX)).unwrap(), None);
    // Another kind of work has its own list.
    assert_eq!(db.next(Task::Tag, Some(a)).unwrap(), Some(b));
}

#[test]
fn failed_work_counts_its_tries_and_keeps_its_reason() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    assert_eq!(db.failed(id, Task::Ocr, "the worker stopped").unwrap(), 1);
    let work = db.work(id, Task::Ocr).unwrap().unwrap();
    assert_eq!(work.state, WorkState::Failed);
    assert_eq!(work.reason, "the worker stopped");
    assert_eq!(db.next(Task::Ocr, None).unwrap(), None);
    // Waiting again keeps the count.
    db.waiting(id, Task::Ocr).unwrap();
    assert_eq!(db.next(Task::Ocr, None).unwrap(), Some(id));
    assert_eq!(db.failed(id, Task::Ocr, "again").unwrap(), 2);
    // A reason is cut to what a message may hold.
    let long = "é".repeat(4000);
    db.failed(id, Task::Tag, &long).unwrap();
    let reason = db.work(id, Task::Tag).unwrap().unwrap().reason;
    assert!(reason.len() <= 4096 && reason.len() > 4000);
    assert!(matches!(
        db.failed(id + 1, Task::Ocr, "x"),
        Err(Error::NoImage)
    ));
}

#[test]
fn work_that_is_set_aside_counts_no_try_and_is_found_by_where_it_stands() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    db.put_text(b, &text("m", "kept")).unwrap();
    db.set_aside(a, Task::Ocr, WorkState::NoAccess).unwrap();
    db.set_aside(b, Task::Ocr, WorkState::OnlineOnly).unwrap();
    let work = db.work(a, Task::Ocr).unwrap().unwrap();
    assert_eq!((work.state, work.tries), (WorkState::NoAccess, 0));
    assert_eq!(db.next(Task::Ocr, None).unwrap(), None);
    let online = |db: &MediaDb| db.in_state(Task::Ocr, WorkState::OnlineOnly).unwrap();
    assert_eq!(online(&db), [b]);
    assert_eq!(db.text(b).unwrap().unwrap().text, "kept");
    db.lock();
    assert!(db.unlock(&secret()).unwrap());
    assert_eq!(online(&db), [b]);
    assert_eq!(db.counts().unwrap().work[0], [0, 0, 0, 0, 1, 1]);
    assert_eq!(db.counts().unwrap().images, 2);
}

#[test]
fn retry_leaves_only_what_is_online_only() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    db.set_aside(a, Task::Ocr, WorkState::NoAccess).unwrap();
    db.set_aside(b, Task::Ocr, WorkState::OnlineOnly).unwrap();
    assert_eq!(db.retry(Task::Ocr).unwrap(), 1);
    assert_eq!(db.counts().unwrap().work[0], [1, 0, 0, 0, 0, 1]);
}

#[test]
fn retry_sets_failed_and_skipped_work_waiting_from_nothing() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    let c = add(&db, "/photos/c.png");
    db.failed(a, Task::Ocr, "x").unwrap();
    db.failed(a, Task::Ocr, "x").unwrap();
    db.set_aside(b, Task::Ocr, WorkState::Skipped).unwrap();
    db.put_text(c, &text("m", "done")).unwrap();
    db.failed(a, Task::Tag, "x").unwrap();
    assert_eq!(db.retry(Task::Ocr).unwrap(), 2);
    for id in [a, b] {
        let work = db.work(id, Task::Ocr).unwrap().unwrap();
        assert_eq!((work.state, work.tries), (WorkState::Waiting, 0));
        assert_eq!(work.reason, "");
    }
    assert_eq!(
        db.work(c, Task::Ocr).unwrap().unwrap().state,
        WorkState::Done
    );
    assert_eq!(
        db.work(a, Task::Tag).unwrap().unwrap().state,
        WorkState::Failed
    );
}

#[test]
fn another_models_result_stays_until_the_new_one_replaces_it() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    db.put_text(a, &text("old", "old text")).unwrap();
    db.put_text(b, &text("new", "new text")).unwrap();
    assert_eq!(db.requeue_other(Task::Ocr, "new").unwrap(), 1);
    assert_eq!(
        db.work(a, Task::Ocr).unwrap().unwrap().state,
        WorkState::Waiting
    );
    assert_eq!(
        db.work(b, Task::Ocr).unwrap().unwrap().state,
        WorkState::Done
    );
    assert_eq!(db.text(a).unwrap().unwrap().text, "old text");
    db.put_text(a, &text("new", "newer text")).unwrap();
    let got = db.text(a).unwrap().unwrap();
    assert_eq!(
        (got.model.as_str(), got.text.as_str()),
        ("new", "newer text")
    );
    assert_eq!(db.requeue_other(Task::Ocr, "new").unwrap(), 0);
}

#[test]
fn the_counts_follow_the_work() {
    let db = db();
    assert_eq!(db.counts().unwrap(), Counts::default());
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/b.png");
    let c = add(&db, "/photos/c.png");
    db.put_text(a, &text("m", "done")).unwrap();
    db.failed(b, Task::Ocr, "x").unwrap();
    db.set_aside(c, Task::Tag, WorkState::Skipped).unwrap();
    let counts = db.counts().unwrap();
    assert_eq!(counts.images, 3);
    assert_eq!(counts.work[0], [1, 1, 1, 0, 0, 0]);
    assert_eq!(counts.work[1], [2, 0, 0, 1, 0, 0]);
    assert_eq!(counts.work[2], [3, 0, 0, 0, 0, 0]);
    db.delete_image(b).unwrap();
    let counts = db.counts().unwrap();
    assert_eq!(counts.images, 2);
    assert_eq!(counts.work[0], [1, 1, 0, 0, 0, 0]);
}

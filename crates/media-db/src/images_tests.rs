use crate::blocks::At;
use crate::records::{MAX_VECTORS, Task, VectorKind, WorkState};
use crate::store::TEXT;
use crate::testing::{add, damage, db, image, pass, tags, text, vector};
use crate::{Error, PassEnd};

#[test]
fn every_record_kind_is_stored_and_read_back() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    assert_eq!(db.image(id).unwrap(), Some(image("/photos/a.png", 10, 20)));
    assert_eq!(db.text(id).unwrap(), None);
    assert_eq!(db.tags(id).unwrap(), None);
    assert!(db.vectors(id).unwrap().is_empty());

    let t = text("ocr-1", "Hello World");
    db.put_text(id, &t).unwrap();
    assert_eq!(db.text(id).unwrap(), Some(t));

    let g = tags("tag-1", &[("Cat", 0.9), ("animal", 0.4)], "A cat on a sofa");
    db.put_tags(id, &g).unwrap();
    assert_eq!(db.tags(id).unwrap(), Some(g));

    let faces = [vector(VectorKind::Face, 0.1), vector(VectorKind::Face, 0.2)];
    db.put_vectors(id, VectorKind::Face, "m", &faces).unwrap();
    let whole = [vector(VectorKind::Image, 0.3)];
    db.put_vectors(id, VectorKind::Image, "m", &whole).unwrap();
    let mut all = db.vectors(id).unwrap();
    all.sort_by(|a, b| a.numbers[0].total_cmp(&b.numbers[0]));
    assert_eq!(all, [faces[0].clone(), faces[1].clone(), whole[0].clone()]);
    // A second write of a kind replaces that kind only.
    db.put_vectors(id, VectorKind::Face, "m", &faces[..1])
        .unwrap();
    assert_eq!(db.vectors(id).unwrap().len(), 2);

    assert_eq!(
        db.work(id, Task::Ocr).unwrap().unwrap().state,
        WorkState::Done
    );
    assert_eq!(db.work(id, Task::Ocr).unwrap().unwrap().model, "ocr-1");
    assert_eq!(
        db.work(id, Task::Tag).unwrap().unwrap().state,
        WorkState::Done
    );
    assert_eq!(
        db.work(id, Task::Faces).unwrap().unwrap().state,
        WorkState::Done
    );
}

#[test]
fn a_record_over_a_limit_or_for_no_image_is_refused() {
    let db = db();
    let id = add(&db, "/photos/a.png");
    let mut long = text("m", "x");
    long.model = String::new();
    assert!(matches!(db.put_text(id, &long), Err(Error::Refused(_))));
    assert_eq!(db.text(id).unwrap(), None);
    let bad = tags("m", &[("cat", 1.5)], "");
    assert!(matches!(db.put_tags(id, &bad), Err(Error::Refused(_))));
    // A vector of the other kind, and one more than an image may have.
    let face = vector(VectorKind::Face, 0.1);
    assert!(matches!(
        db.put_vectors(id, VectorKind::Image, "m", std::slice::from_ref(&face)),
        Err(Error::Refused(_))
    ));
    let many = vec![face.clone(); MAX_VECTORS];
    db.put_vectors(id, VectorKind::Face, "m", &many).unwrap();
    assert!(matches!(
        db.put_vectors(
            id,
            VectorKind::Image,
            "m",
            &[vector(VectorKind::Image, 0.1)]
        ),
        Err(Error::Refused(_))
    ));
    assert_eq!(db.vectors(id).unwrap().len(), MAX_VECTORS);
    assert!(matches!(
        db.put_text(id + 1, &text("m", "x")),
        Err(Error::NoImage)
    ));
    let mut seen = db.pass();
    assert!(matches!(seen.see(&image("", 1, 1)), Err(Error::Refused(_))));
}

#[test]
fn a_pass_adds_keeps_changes_and_removes() {
    let db = db();
    let a = image("/photos/a.png", 10, 20);
    let b = image("/photos/b.png", 11, 21);
    let end = pass(&db, &[a.clone(), b.clone(), a.clone()]);
    assert_eq!(end.added, 2);
    let ia = db.id_of("/photos/a.png").unwrap().unwrap();
    let ib = db.id_of("/photos/b.png").unwrap().unwrap();
    assert_ne!(ia, ib);
    db.put_text(ia, &text("m", "kept text")).unwrap();
    db.put_text(ib, &text("m", "gone text")).unwrap();
    assert_eq!(pass(&db, &[a.clone(), b.clone()]), PassEnd::default());
    assert_eq!(
        db.work(ia, Task::Ocr).unwrap().unwrap().state,
        WorkState::Done
    );

    // A changed image keeps its text and has its work waiting again.
    let changed = image("/photos/a.png", 99, 20);
    let end = pass(&db, std::slice::from_ref(&changed));
    assert_eq!((end.changed, end.removed, end.added), (1, 1, 0));
    assert_eq!(db.id_of("/photos/a.png").unwrap(), Some(ia));
    assert_eq!(db.image(ia).unwrap(), Some(changed));
    assert_eq!(db.text(ia).unwrap().unwrap().text, "kept text");
    assert_eq!(
        db.work(ia, Task::Ocr).unwrap().unwrap().state,
        WorkState::Waiting
    );
    // A removed image has no record left.
    assert_eq!(db.id_of("/photos/b.png").unwrap(), None);
    assert_eq!(db.image(ib).unwrap(), None);
    assert_eq!(db.text(ib).unwrap(), None);
    assert_eq!(db.work(ib, Task::Ocr).unwrap(), None);
    assert_eq!(db.counts().unwrap().images, 1);
}

#[test]
fn a_moved_file_keeps_its_records_and_only_one_file_takes_them() {
    let db = db();
    pass(&db, &[image("/photos/old/a.png", 10, 20)]);
    let id = db.id_of("/photos/old/a.png").unwrap().unwrap();
    db.put_text(id, &text("m", "moved text")).unwrap();
    let end = pass(
        &db,
        &[
            image("/photos/new/a.png", 10, 20),
            image("/photos/other/a.png", 10, 20),
        ],
    );
    assert_eq!((end.moved, end.added, end.removed), (1, 1, 0));
    assert_eq!(db.id_of("/photos/old/a.png").unwrap(), None);
    let new = db.id_of("/photos/new/a.png").unwrap().unwrap();
    let other = db.id_of("/photos/other/a.png").unwrap().unwrap();
    let (took, fresh) = if new == id {
        (new, other)
    } else {
        (other, new)
    };
    assert_eq!(took, id);
    assert_eq!(db.text(took).unwrap().unwrap().text, "moved text");
    assert_eq!(
        db.work(took, Task::Ocr).unwrap().unwrap().state,
        WorkState::Done
    );
    assert_eq!(db.text(fresh).unwrap(), None);
    // Another name, size or time is another file.
    let end = pass(&db, &[image("/photos/new/b.png", 10, 20)]);
    assert_eq!((end.moved, end.added, end.removed), (0, 1, 2));
}

#[test]
fn a_pass_leaves_what_is_outside_its_folders() {
    let db = db();
    let outside = add(&db, "/elsewhere/a.png");
    let end = pass(&db, &[image("/photos/a.png", 1, 1)]);
    assert_eq!((end.added, end.removed), (1, 0));
    assert!(db.image(outside).unwrap().is_some());
    // "/photos2" is not under "/photos".
    let near = add(&db, "/photos2/a.png");
    assert_eq!(pass(&db, &[]).removed, 1);
    assert!(db.image(near).unwrap().is_some());
}

#[test]
fn one_image_or_a_folder_is_deleted() {
    let db = db();
    let a = add(&db, "/photos/x/a.png");
    let b = add(&db, "/photos/x/b.png");
    let c = add(&db, "/photos/y/c.png");
    for id in [a, b, c] {
        db.put_text(id, &text("m", "some text")).unwrap();
        db.put_tags(id, &tags("m", &[("cat", 0.5)], "desc"))
            .unwrap();
        db.put_vectors(
            id,
            VectorKind::Image,
            "m",
            &[vector(VectorKind::Image, 0.1)],
        )
        .unwrap();
    }
    db.delete_image(a).unwrap();
    assert_eq!(db.image(a).unwrap(), None);
    assert_eq!(db.id_of("/photos/x/a.png").unwrap(), None);
    assert_eq!(db.tags(a).unwrap(), None);
    assert!(db.vectors(a).unwrap().is_empty());
    assert_eq!(db.search_category("cat", 0.0).unwrap().len(), 2);
    assert_eq!(db.delete_under("/photos/x", &[]).unwrap(), 1);
    assert_eq!(db.image(b).unwrap(), None);
    assert!(db.image(c).unwrap().is_some());
    let counts = db.counts().unwrap();
    assert_eq!(counts.images, 1);
    assert_eq!(counts.work[0], [0, 1, 0, 0, 0, 0]);
    assert_eq!(db.search_category("cat", 0.0).unwrap().len(), 1);
}

#[test]
fn a_changed_or_copied_record_is_refused_and_its_work_waits() {
    let db = db();
    let images: Vec<_> = (1..=65)
        .map(|n| image(&format!("/photos/{n}.png"), n, 1))
        .collect();
    pass(&db, &images);
    let (a, b) = (1, 65);
    let key = |id| [&At::shared(id).key()[..], &[0, 0]].concat();
    db.put_text(a, &text("m", "text of a")).unwrap();
    let first = db.raw(TEXT.def, &key(a)).unwrap();
    db.put_text(a, &text("m", "text of a")).unwrap();
    // Two writes of the same block differ.
    let sealed = db.raw(TEXT.def, &key(a)).unwrap();
    assert_ne!(first, sealed);
    db.put_text(b, &text("m", "text of b")).unwrap();
    // A's block copied over B's.
    db.raw_put(TEXT.def, &key(b), &sealed);
    assert_eq!(db.text(b).unwrap(), None);
    assert_eq!(
        db.work(b, Task::Ocr).unwrap().unwrap().state,
        WorkState::Waiting
    );
    assert!(db.raw(TEXT.def, &key(b)).is_none());
    // One byte of A's block changed.
    damage(&db, &TEXT, At::shared(a));
    assert_eq!(db.text(a).unwrap(), None);
    assert_eq!(
        db.work(a, Task::Ocr).unwrap().unwrap().state,
        WorkState::Waiting
    );
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut found = 0;
    db.search_text("text of", &cancel, 10, &mut |rows| found += rows.len())
        .unwrap();
    assert_eq!(found, 0);
}

#[test]
fn a_folder_at_another_place_keeps_the_records_of_its_images() {
    let db = db();
    let a = add(&db, "/old/x/a.png");
    let near = add(&db, "/old2/a.png");
    // Another drive was at the new place before.
    let before = add(&db, "/new/x/a.png");
    db.put_text(a, &text("m", "kept")).unwrap();
    let moves = [("/old".to_owned(), "/new/".to_owned())];
    assert_eq!(db.move_folders(&moves).unwrap(), 1);
    assert_eq!(db.id_of("/old/x/a.png").unwrap(), None);
    assert_eq!(db.id_of("/new/x/a.png").unwrap(), Some(a));
    assert_eq!(db.image(a).unwrap().unwrap().path, "/new/x/a.png");
    assert_eq!(db.text(a).unwrap().unwrap().text, "kept");
    assert_eq!(db.image(before).unwrap(), None);
    assert_eq!(db.id_of("/old2/a.png").unwrap(), Some(near));
    // Two that changed places.
    let b = add(&db, "/other/x/a.png");
    let swap = [
        ("/new".to_owned(), "/other".to_owned()),
        ("/other".to_owned(), "/new".to_owned()),
    ];
    assert_eq!(db.move_folders(&swap).unwrap(), 2);
    assert_eq!(db.id_of("/other/x/a.png").unwrap(), Some(a));
    assert_eq!(db.id_of("/new/x/a.png").unwrap(), Some(b));
}

#[test]
fn what_another_folder_has_too_is_not_deleted_with_a_folder() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/x/b.png");
    let kept = ["/photos/x".to_owned()];
    assert_eq!(db.delete_under("/photos", &kept).unwrap(), 1);
    assert_eq!(db.image(a).unwrap(), None);
    assert!(db.image(b).unwrap().is_some());
}

#[test]
fn a_pass_leaves_the_folders_it_keeps() {
    let db = db();
    let a = add(&db, "/photos/a.png");
    let b = add(&db, "/photos/x/b.png");
    let mut pass = db.pass();
    pass.keep(vec!["/photos/x".to_owned()]);
    let end = pass.finish(Some(&["/photos".to_owned()])).unwrap();
    assert_eq!(end.removed, 1);
    assert_eq!(db.image(a).unwrap(), None);
    assert!(db.image(b).unwrap().is_some());
}

#[test]
fn an_image_in_no_place_of_the_index_is_taken_over_or_goes() {
    let db = db();
    let a = add(&db, "/away/a.png");
    let b = add(&db, "/away/b.png");
    let offline = add(&db, "/offline/a.png");
    let mut pass = db.pass();
    pass.only_in(vec!["/photos".into(), "/offline".into()]);
    pass.see(&image("/photos/a.png", 10, 20)).unwrap();
    let end = pass.finish(Some(&["/photos".to_owned()])).unwrap();
    assert_eq!((end.moved, end.added, end.removed), (1, 0, 1));
    assert_eq!(db.id_of("/photos/a.png").unwrap(), Some(a));
    assert_eq!(db.image(b).unwrap(), None);
    assert!(db.image(offline).unwrap().is_some());
}

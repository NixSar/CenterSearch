use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use core_protocol::health::HealthConfig;
use core_protocol::images::WorkKind;
use core_protocol::message::{ImageId, RequestId};
use media_db::{Cost, Image, MediaDb, Secret, Task, WorkState};

use super::*;

#[derive(Default)]
struct Fake {
    runs: HashMap<String, u64>,
    next: RequestId,
    loads: Vec<(RequestId, String, WorkKind, String)>,
    sent: Vec<(RequestId, WorkKind, ImageId, String)>,
    /// The runs the service ended.
    ended: HashSet<u64>,
    /// The runs that stood still.
    hung: HashSet<u64>,
    refuse: HashSet<String>,
    wait: HashSet<String>,
    /// Not there, not allowed, only online.
    gone: HashSet<String>,
    closed: HashSet<String>,
    online: HashSet<String>,
    /// Not taken the first time, as while a file is being opened.
    later: HashSet<String>,
    /// Times an image that must wait was asked about.
    asked: usize,
}

impl Workers for Fake {
    fn run(&self, worker: &str) -> Option<u64> {
        self.runs.get(worker).copied()
    }
    fn end(&self, _worker: &str, run: u64) -> End {
        match () {
            _ if self.ended.contains(&run) => End::ByService,
            _ if self.hung.contains(&run) => End::Hung,
            _ => End::Crashed,
        }
    }
    fn load(&mut self, worker: &str, run: u64, kind: WorkKind, model: &str) -> Option<RequestId> {
        assert_eq!(self.run(worker), Some(run));
        self.next += 1;
        self.loads
            .push((self.next, worker.into(), kind, model.into()));
        Some(self.next)
    }
    fn work(&mut self, worker: &str, run: u64, kind: WorkKind, image: ImageId, path: &str) -> Sent {
        assert_eq!(self.run(worker), Some(run));
        if self.refuse.contains(path) {
            return Sent::Refused("too large".into());
        }
        for (list, sent) in [
            (&self.gone, Sent::Gone),
            (&self.closed, Sent::NoAccess),
            (&self.online, Sent::OnlineOnly),
        ] {
            if list.contains(path) {
                return sent;
            }
        }
        if self.wait.contains(path) {
            self.asked += 1;
            return Sent::Wait;
        }
        if self.later.remove(path) {
            return Sent::NotNow;
        }
        self.next += 1;
        self.sent.push((self.next, kind, image, path.into()));
        Sent::Id(self.next)
    }
}

impl Queue {
    /// Compares the files with the store and stores what was found.
    fn pass(
        &mut self,
        found: &Found,
        folders: &[String],
        places: Option<Vec<String>>,
    ) -> media_db::Result<PassEnd> {
        let db = Arc::clone(&self.db);
        let pass = compare(&db, found, places, self.left_out())?;
        self.store(pass, folders)
    }
}

/// The worker stands still on the file it has, is started again and has
/// its model loaded.
fn hang(queue: &mut Queue, fake: &mut Fake, now: Instant) {
    let run = fake.runs.get_mut("w").unwrap();
    fake.hung.insert(*run);
    *run += 1;
    queue.step(now, fake);
    let load = fake.loads.last().unwrap().0;
    queue.answer("w", load, Answer::ModelLoaded, now);
}

fn image(path: &str) -> Image {
    Image {
        path: path.into(),
        size: 10,
        modified: 20,
    }
}

fn found(images: &[Image]) -> Found {
    Found {
        images: images.to_vec(),
        ..Found::default()
    }
}

fn folders() -> Vec<String> {
    vec!["/photos".into()]
}

/// A queue over `count` images, the test worker picked for text and its
/// model loaded.
fn ready(count: usize) -> (Queue, Fake, Arc<MediaDb>, Instant) {
    ready_in(MediaDb::in_memory().unwrap(), count)
}

fn ready_in(db: MediaDb, count: usize) -> (Queue, Fake, Arc<MediaDb>, Instant) {
    let db = Arc::new(db);
    let cost = Cost { kib: 64, passes: 1 };
    let key = media_db::crypt::random_key().unwrap();
    db.init(&Secret::store(key), cost).unwrap();
    let mut queue = Queue::new(Arc::clone(&db), HealthConfig::default());
    let images: Vec<Image> = (0..count)
        .map(|i| image(&format!("/photos/{i}.png")))
        .collect();
    queue.pass(&found(&images), &folders(), None).unwrap();
    let mut fake = Fake::default();
    fake.runs.insert("w".into(), 1);
    queue.set_pick(
        WorkKind::Ocr,
        Some(Pick {
            loads: true,
            model: "m.gguf".into(),
            worker: "w".into(),
        }),
    );
    let now = Instant::now();
    queue.step(now, &mut fake);
    let (id, worker, kind, model) = fake.loads.last().cloned().unwrap();
    assert_eq!(
        (worker.as_str(), kind, model.as_str()),
        ("w", WorkKind::Ocr, "m.gguf")
    );
    queue.answer("w", id, Answer::ModelLoaded, now);
    (queue, fake, db, now)
}

fn text(text: &str) -> Answer {
    Answer::Text {
        text: text.into(),
        cut: false,
        boxes: Vec::new(),
    }
}

fn state(db: &MediaDb, image: ImageId) -> (WorkState, u32) {
    let work = db.work(image, Task::Ocr).unwrap().unwrap();
    (work.state, work.tries)
}

#[test]
fn new_changed_moved_and_gone_images_are_told_to_the_store() {
    let (mut queue, _, db, _) = ready(0);
    let first = queue
        .pass(
            &found(&[image("/photos/a.png"), image("/photos/b.png")]),
            &folders(),
            None,
        )
        .unwrap();
    assert_eq!((first.added, first.removed), (2, 0));
    let mut changed = image("/photos/a.png");
    changed.size = 11;
    let second = queue
        .pass(&found(&[changed, image("/photos/c.png")]), &folders(), None)
        .unwrap();
    assert_eq!(
        (second.added, second.changed, second.removed),
        (1, 1, 1),
        "b is gone, c is new, a changed"
    );
    assert_eq!(db.counts().unwrap().images, 2);
    assert!(db.id_of("/photos/b.png").unwrap().is_none());
}

#[test]
fn work_goes_on_while_files_are_compared_with_the_store() {
    let (mut queue, mut fake, db, now) = ready(2);
    let there = [image("/photos/0.png"), image("/photos/2.png")];
    let pass = compare(&db, &found(&there), None, queue.left_out()).unwrap();
    queue.step(now, &mut fake);
    let (id, _, read, _) = fake.sent[0].clone();
    queue.answer("w", id, text("hello"), now);
    let end = queue.store(pass, &folders()).unwrap();
    assert_eq!((end.added, end.changed, end.removed), (1, 0, 1));
    assert_eq!(db.text(read).unwrap().unwrap().text, "hello");
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[1].3, "/photos/2.png");
}

#[test]
fn a_store_locked_while_files_are_compared_takes_nothing() {
    let (mut queue, _, db, _) = ready(1);
    let pass = compare(&db, &found(&[]), None, queue.left_out()).unwrap();
    db.lock();
    let end = queue.store(pass, &folders());
    assert!(matches!(end, Err(media_db::Error::Locked)));
}

#[test]
fn images_are_handed_over_one_at_a_time_and_the_text_is_stored() {
    let (mut queue, mut fake, db, now) = ready(3);
    queue.step(now, &mut fake);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 1, "one image at a time");
    let (id, kind, image, path) = fake.sent[0].clone();
    assert_eq!((kind, path.as_str()), (WorkKind::Ocr, "/photos/0.png"));
    queue.answer("w", id, text("hello"), now);
    let stored = db.text(image).unwrap().unwrap();
    assert_eq!(
        (stored.text.as_str(), stored.model.as_str()),
        ("hello", "m.gguf")
    );
    assert_eq!(state(&db, image).0, WorkState::Done);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 2);
    assert_eq!(fake.sent[1].3, "/photos/1.png");
}

#[test]
fn a_queue_with_only_held_files_left_is_at_rest() {
    let (mut queue, mut fake, _, now) = ready(2);
    assert!(!queue.at_rest(WorkKind::Ocr));
    fake.wait.insert("/photos/1.png".into());
    queue.step(now, &mut fake);
    assert!(!queue.at_rest(WorkKind::Ocr), "one is out");
    queue.answer("w", fake.sent[0].0, text("t"), now);
    queue.step(now, &mut fake);
    assert!(queue.at_rest(WorkKind::Ocr));
    let images = [image("/photos/0.png"), image("/photos/1.png")];
    queue.pass(&found(&images), &folders(), None).unwrap();
    assert!(!queue.at_rest(WorkKind::Ocr));
}

/// A drive taken away leaves its folder empty: what was read there stays
/// until the index says that the file is gone.
#[test]
fn a_file_that_is_not_there_keeps_its_text_until_the_next_pass() {
    let (mut queue, mut fake, db, now) = ready(2);
    queue.step(now, &mut fake);
    let (id, _, read, path) = fake.sent[0].clone();
    queue.answer("w", id, text("hello"), now);
    db.waiting(read, Task::Ocr).unwrap();
    fake.gone.extend([path, "/photos/1.png".to_owned()]);
    queue.step(now, &mut fake);
    assert_eq!(db.text(read).unwrap().unwrap().text, "hello");
    assert!(db.id_of("/photos/1.png").unwrap().is_none(), "nothing read");
    queue.pass(&found(&[]), &folders(), None).unwrap();
    assert!(db.id_of("/photos/0.png").unwrap().is_none());
}

#[test]
fn a_failed_image_is_tried_once_more_and_then_stays_failed() {
    let (mut queue, mut fake, db, now) = ready(2);
    queue.step(now, &mut fake);
    let (id, _, image, _) = fake.sent[0].clone();
    queue.answer("w", id, Answer::Failed("cannot read it".into()), now);
    assert_eq!(state(&db, image), (WorkState::Waiting, 1));
    queue.step(now, &mut fake);
    let (id, _, again, _) = fake.sent[1].clone();
    assert_eq!(again, image, "tried once more");
    queue.answer("w", id, Answer::Failed("cannot read it".into()), now);
    assert_eq!(state(&db, image), (WorkState::Failed, 2));
    let work = db.work(image, Task::Ocr).unwrap().unwrap();
    assert_eq!(work.reason, "cannot read it");
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[2].3, "/photos/1.png", "the next image goes on");
}

#[test]
fn a_worker_that_stops_on_an_image_has_that_try_counted() {
    let (mut queue, mut fake, db, now) = ready(1);
    queue.step(now, &mut fake);
    let image = fake.sent[0].2;
    fake.runs.insert("w".into(), 2);
    queue.step(now, &mut fake);
    assert_eq!(state(&db, image), (WorkState::Waiting, 1));
    assert_eq!(fake.loads.len(), 2, "the model is loaded again");
    let id = fake.loads[1].0;
    queue.answer("w", id, Answer::ModelLoaded, now);
    queue.step(now, &mut fake);
    fake.runs.insert("w".into(), 3);
    queue.step(now, &mut fake);
    assert_eq!(state(&db, image), (WorkState::Failed, 2));
}

#[test]
fn a_file_may_take_as_long_as_it_needs() {
    let (mut queue, mut fake, db, now) = ready(1);
    queue.step(now, &mut fake);
    let (id, _, image, _) = fake.sent[0].clone();
    let later = now + Duration::from_secs(24 * 3600);
    queue.step(later, &mut fake);
    assert!(queue.working() && fake.sent.len() == 1);
    queue.answer("w", id, text("t"), later);
    assert_eq!(state(&db, image), (WorkState::Done, 0));
}

#[test]
fn a_file_the_worker_hangs_on_goes_behind_the_others_and_the_third_time_fails() {
    let (mut queue, mut fake, db, now) = ready(3);
    queue.step(now, &mut fake);
    let image = fake.sent[0].2;
    hang(&mut queue, &mut fake, now);
    assert_eq!(state(&db, image), (WorkState::Waiting, 0), "no try counted");
    for turn in [1, 2] {
        queue.step(now, &mut fake);
        assert_ne!(fake.sent[turn].2, image, "the others go first");
        queue.answer("w", fake.sent[turn].0, text("t"), now);
    }
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[3].2, image);
    // One that came meanwhile goes before it too.
    let images = ["0", "1", "2", "new"].map(image_at);
    queue.pass(&found(&images), &folders(), None).unwrap();
    hang(&mut queue, &mut fake, now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[4].3, "/photos/new.png");
    queue.answer("w", fake.sent[4].0, text("t"), now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[5].2, image);
    hang(&mut queue, &mut fake, now);
    assert_eq!(state(&db, image).0, WorkState::Failed);
    let reason = db.work(image, Task::Ocr).unwrap().unwrap().reason;
    assert_eq!(reason, "The plugin stood still on this file three times.");
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 6);

    // Tried again by the user it starts from nothing.
    queue.retry();
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[6].2, image);
    hang(&mut queue, &mut fake, now);
    assert_eq!(state(&db, image).0, WorkState::Waiting);
}

#[test]
fn files_the_worker_hung_on_come_in_the_order_they_hung() {
    let (mut queue, mut fake, _, now) = ready(2);
    for _ in 0..4 {
        queue.step(now, &mut fake);
        hang(&mut queue, &mut fake, now);
    }
    let sent: Vec<&str> = fake.sent.iter().map(|s| s.3.as_str()).collect();
    let (a, b) = ("/photos/0.png", "/photos/1.png");
    assert_eq!(sent, [a, b, a, b]);
}

#[test]
fn files_that_are_not_opened_are_told_apart_and_none_has_failed() {
    let (mut queue, mut fake, db, now) = ready(4);
    fake.gone.insert("/photos/0.png".into());
    fake.closed.insert("/photos/1.png".into());
    fake.online.insert("/photos/2.png".into());
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[0].3, "/photos/3.png");
    queue.answer("w", fake.sent[0].0, text("t"), now);
    let counts = |db: &MediaDb| db.counts().unwrap().work[0];
    assert_eq!(counts(&db), [0, 1, 0, 0, 1, 1]);
    assert!(db.id_of("/photos/0.png").unwrap().is_none());

    // One that is there again is new.
    fake.gone.clear();
    let images = ["0", "1", "2", "3"].map(image_at);
    queue.pass(&found(&images), &folders(), None).unwrap();
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[1].3, "/photos/0.png");
    queue.answer("w", fake.sent[1].0, text("t"), now);

    // On the disk now.
    let online = online_only(&db);
    let paths: Vec<&str> = online.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["/photos/2.png"]);
    fake.online.clear();
    queue.on_disk(&online);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[2].3, "/photos/2.png");
    queue.answer("w", fake.sent[2].0, text("t"), now);

    fake.closed.clear();
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 3, "it waits for the user");
    queue.retry();
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[3].3, "/photos/1.png");
}

/// The path and the reason of each file told of as not read.
fn not_read(events: Vec<Event>) -> Vec<(String, String)> {
    let told = events.into_iter().filter_map(|event| match event {
        Event::NotRead {
            worker,
            path,
            reason,
        } => {
            assert_eq!(worker, "w");
            Some((path, reason))
        }
        _ => None,
    });
    told.collect()
}

fn told(path: &str, reason: &str) -> Vec<(String, String)> {
    vec![(path.into(), reason.into())]
}

#[test]
fn a_file_that_is_not_read_is_told_with_its_path_and_the_reason() {
    let (mut queue, mut fake, _, now) = ready(4);
    fake.refuse.insert("/photos/0.png".into());
    fake.closed.insert("/photos/1.png".into());
    fake.online.insert("/photos/2.png".into());
    let events = queue.step(now, &mut fake);
    let mut expected = told("/photos/0.png", "too large");
    expected.extend(told("/photos/1.png", NO_ACCESS));
    assert_eq!(not_read(events), expected, "none that is only online");

    let answer = Answer::Failed("cannot read it".into());
    let events = queue.answer("w", fake.sent[0].0, answer, now);
    assert_eq!(not_read(events), told("/photos/3.png", "cannot read it"));
}

#[test]
fn the_file_a_worker_crashed_or_stood_still_on_is_told() {
    let (mut queue, mut fake, _, now) = ready(1);
    queue.step(now, &mut fake);
    fake.runs.insert("w".into(), 2);
    let events = queue.step(now, &mut fake);
    assert_eq!(not_read(events), told("/photos/0.png", STOPPED));

    queue.answer("w", fake.loads[1].0, Answer::ModelLoaded, now);
    queue.step(now, &mut fake);
    fake.hung.insert(2);
    fake.runs.insert("w".into(), 3);
    let events = queue.step(now, &mut fake);
    assert_eq!(not_read(events), told("/photos/0.png", STILL));
}

/// The last crash turns the worker off: nothing is picked any more.
#[test]
fn the_file_a_worker_was_turned_off_on_is_told_when_the_work_halts() {
    let (mut queue, mut fake, _, now) = ready(1);
    queue.step(now, &mut fake);
    let events = queue.halt(|_, _| End::Crashed);
    assert_eq!(not_read(events), told("/photos/0.png", STOPPED));
    assert_eq!(queue.halt(|_, _| End::Crashed), []);

    queue.step(now, &mut fake);
    assert_eq!(queue.halt(|_, _| End::ByService), [], "as the user wanted");
}

/// Works on this many files, each this long, and gives the events.
fn work_on(
    queue: &mut Queue,
    fake: &mut Fake,
    now: &mut Instant,
    count: usize,
    took: Duration,
) -> Vec<Event> {
    let mut events = Vec::new();
    for _ in 0..count {
        events.extend(queue.step(*now, fake));
        *now += took;
        let id = fake.sent.last().unwrap().0;
        events.extend(queue.answer("w", id, text("t"), *now));
    }
    events
}

#[test]
fn a_slow_worker_is_told_of_until_its_usual_time_is_measured_anew() {
    let (mut queue, mut fake, _, mut now) = ready(130);
    let (fast, slow) = (Duration::from_millis(100), Duration::from_secs(60));
    assert_eq!(work_on(&mut queue, &mut fake, &mut now, 50, fast), []);
    let events = work_on(&mut queue, &mut fake, &mut now, 11, slow);
    assert!(matches!(&events[..], [Event::Slow { worker, .. }] if worker == "w"));
    // Its settings changed.
    queue.forget_speed("w");
    let events = work_on(&mut queue, &mut fake, &mut now, 60, slow);
    assert!(
        matches!(&events[..], [Event::Recovered { .. }]),
        "{events:?}"
    );
}

#[test]
fn an_image_whose_worker_the_service_ended_waits_without_a_try_counted() {
    let (mut queue, mut fake, db, now) = ready(1);
    queue.step(now, &mut fake);
    let image = fake.sent[0].2;
    fake.ended.insert(1);
    fake.runs.remove("w");
    queue.step(now, &mut fake);
    assert_eq!(state(&db, image), (WorkState::Waiting, 0));
    fake.runs.insert("w".into(), 2);
    queue.step(now, &mut fake);
    queue.answer("w", fake.loads[1].0, Answer::ModelLoaded, now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent[1].2, image);
}

#[test]
fn an_image_given_back_waits_for_the_next_pass_and_the_second_time_counts() {
    let (mut queue, mut fake, db, now) = ready(2);
    queue.step(now, &mut fake);
    let (id, _, image, _) = fake.sent[0].clone();
    queue.answer("w", id, Answer::GivenBack, now);
    assert_eq!(state(&db, image), (WorkState::Waiting, 0));
    queue.step(now, &mut fake);
    let (id, _, next, _) = fake.sent[1].clone();
    assert_ne!(next, image, "the others go on");
    queue.answer("w", id, text("t"), now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 2);

    let images = [image_at("0"), image_at("1")];
    for (turn, tries) in [(2, 1), (3, 2)] {
        queue.pass(&found(&images), &folders(), None).unwrap();
        queue.step(now, &mut fake);
        assert_eq!(fake.sent[turn].2, image);
        queue.answer("w", fake.sent[turn].0, Answer::GivenBack, now);
        assert_eq!(state(&db, image).1, tries);
    }
    assert_eq!(state(&db, image).0, WorkState::Failed);
}

fn image_at(name: &str) -> Image {
    image(&format!("/photos/{name}.png"))
}

#[test]
fn a_refused_image_has_a_try_counted_and_a_held_one_is_passed_over() {
    let (mut queue, mut fake, db, now) = ready(3);
    fake.refuse.insert("/photos/0.png".into());
    fake.wait.insert("/photos/1.png".into());
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 1);
    assert_eq!(fake.sent[0].3, "/photos/2.png");
    let refused = db.id_of("/photos/0.png").unwrap().unwrap();
    let held = db.id_of("/photos/1.png").unwrap().unwrap();
    assert_eq!(state(&db, refused), (WorkState::Waiting, 1));
    assert_eq!(state(&db, held), (WorkState::Waiting, 0));
    queue.answer("w", fake.sent[0].0, text("x"), now);
    queue.step(now, &mut fake);
    assert_eq!(state(&db, refused), (WorkState::Failed, 2));
    assert_eq!(
        db.work(refused, Task::Ocr).unwrap().unwrap().reason,
        "too large"
    );
}

#[test]
fn failed_and_skipped_images_wait_again_after_a_retry() {
    let (mut queue, mut fake, db, now) = ready(1);
    for _ in 0..2 {
        queue.step(now, &mut fake);
        let id = fake.sent.last().unwrap().0;
        queue.answer("w", id, Answer::Failed("no".into()), now);
    }
    let image = fake.sent[0].2;
    assert_eq!(state(&db, image).0, WorkState::Failed);
    queue.retry();
    assert_eq!(state(&db, image), (WorkState::Waiting, 0));
}

#[test]
fn a_refused_model_gets_no_work_and_a_new_pick_is_loaded() {
    let (mut queue, mut fake, _, now) = ready(1);
    queue.set_pick(
        WorkKind::Ocr,
        Some(Pick {
            loads: true,
            model: "other.gguf".into(),
            worker: "w".into(),
        }),
    );
    queue.step(now, &mut fake);
    assert_eq!(fake.loads.len(), 2);
    assert_eq!(fake.loads[1].3, "other.gguf");
    queue.answer(
        "w",
        fake.loads[1].0,
        Answer::ModelRefused("not a model".into()),
        now,
    );
    queue.step(now, &mut fake);
    queue.step(now, &mut fake);
    assert!(fake.sent.is_empty());
    assert_eq!(fake.loads.len(), 2, "not asked again");
    assert_eq!(queue.model_refused(WorkKind::Ocr), Some("not a model"));
}

#[test]
fn an_answer_of_another_kind_or_for_another_task_is_not_stored() {
    let (mut queue, mut fake, db, now) = ready(1);
    queue.step(now, &mut fake);
    let (id, _, image, _) = fake.sent[0].clone();
    queue.answer("w", id + 100, text("stray"), now);
    assert!(db.text(image).unwrap().is_none());
    queue.answer(
        "w",
        id,
        Answer::Tags {
            categories: Vec::new(),
            description: "a dog".into(),
        },
        now,
    );
    assert!(db.text(image).unwrap().is_none());
    assert_eq!(state(&db, image), (WorkState::Waiting, 1));
}

#[test]
fn an_answer_from_another_plugin_with_the_right_number_is_not_taken() {
    let (mut queue, mut fake, db, now) = ready(1);
    queue.step(now, &mut fake);
    let (id, _, image, _) = fake.sent[0].clone();
    queue.answer("other", id, text("made up"), now);
    assert!(db.text(image).unwrap().is_none());
    queue.answer("other", id, Answer::Failed("made up".into()), now);
    assert_eq!(state(&db, image), (WorkState::Waiting, 0));
    queue.answer("w", id, text("real"), now);
    assert_eq!(db.text(image).unwrap().unwrap().text, "real");

    // A model's load is answered by the worker that was asked.
    queue.set_pick(
        WorkKind::Ocr,
        Some(Pick {
            loads: true,
            model: "other.gguf".into(),
            worker: "w".into(),
        }),
    );
    queue.step(now, &mut fake);
    let load = fake.loads.last().unwrap().0;
    queue.answer("other", load, Answer::ModelRefused("made up".into()), now);
    assert_eq!(queue.model_refused(WorkKind::Ocr), None);
    queue.answer("other", load, Answer::ModelLoaded, now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 1, "no work before the worker's own answer");
    queue.answer("w", load, Answer::ModelLoaded, now);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 2);
}

#[test]
fn images_that_must_wait_are_asked_about_a_few_at_a_step_and_once_a_pass() {
    let (mut queue, mut fake, _, now) = ready(300);
    for i in 0..300 {
        fake.wait.insert(format!("/photos/{i}.png"));
    }
    queue.step(now, &mut fake);
    assert_eq!(fake.asked, 64, "a step stays short");
    for _ in 0..10 {
        queue.step(now, &mut fake);
    }
    assert_eq!(fake.asked, 300, "each is asked about once");

    // One that can be opened again is handed over after the next pass.
    fake.wait.remove("/photos/7.png");
    queue.step(now, &mut fake);
    assert!(fake.sent.is_empty());
    let images: Vec<Image> = (0..300)
        .map(|i| image(&format!("/photos/{i}.png")))
        .collect();
    queue.pass(&found(&images), &folders(), None).unwrap();
    for _ in 0..10 {
        queue.step(now, &mut fake);
    }
    assert_eq!(fake.sent.len(), 1);
    assert_eq!(fake.sent[0].3, "/photos/7.png");
}

#[test]
fn the_speed_counts_the_images_done_in_the_last_minute() {
    let (mut queue, mut fake, _, now) = ready(3);
    for _ in 0..3 {
        queue.step(now, &mut fake);
        let id = fake.sent.last().unwrap().0;
        queue.answer("w", id, text("x"), now);
    }
    assert_eq!(queue.per_minute(WorkKind::Ocr, now), 3.0);
    assert_eq!(
        queue.per_minute(WorkKind::Ocr, now + Duration::from_secs(61)),
        0.0
    );
}

#[test]
fn the_time_of_a_pdf_is_left_out_of_the_usual_speed() {
    let (mut queue, mut fake, _, mut now) = ready(50);
    let fast = Duration::from_millis(100);
    assert_eq!(work_on(&mut queue, &mut fake, &mut now, 50, fast), []);
    let scans: Vec<Image> = (0..20)
        .map(|i| image(&format!("/photos/scan {i}.PDF")))
        .collect();
    queue.pass(&found(&scans), &folders(), None).unwrap();
    let long = Duration::from_secs(9 * 60);
    assert_eq!(work_on(&mut queue, &mut fake, &mut now, 20, long), []);
}

#[test]
fn a_path_over_the_limit_leaves_the_others_to_be_read() {
    let (mut queue, _, db, _) = ready(0);
    let long = image(&format!("/photos/{}.png", "x".repeat(70_000)));
    let end = queue
        .pass(&found(&[long, image("/photos/a.png")]), &folders(), None)
        .unwrap();
    assert_eq!(end.added, 1);
    assert!(db.id_of("/photos/a.png").unwrap().is_some());
}

#[test]
fn an_image_not_taken_yet_is_asked_about_next_without_those_before_it() {
    let (mut queue, mut fake, _, now) = ready(3);
    fake.wait.insert("/photos/0.png".into());
    fake.later.insert("/photos/1.png".into());
    queue.step(now, &mut fake);
    assert!(fake.sent.is_empty());
    queue.step(now, &mut fake);
    assert_eq!((fake.asked, fake.sent[0].3.as_str()), (1, "/photos/1.png"));
}

#[test]
fn a_full_disk_ends_the_work_and_says_why() {
    let full = Arc::new(AtomicBool::new(false));
    let (mut queue, mut fake, _, now) =
        ready_in(MediaDb::in_memory_until(Arc::clone(&full)).unwrap(), 2);
    queue.step(now, &mut fake);
    assert_eq!(fake.sent.len(), 1);
    full.store(true, Ordering::Relaxed);
    let e = queue
        .pass(&found(&[image("/photos/0.png")]), &folders(), None)
        .unwrap_err();
    assert!(e.is_store(), "{e}");
    let id = fake.sent[0].0;
    queue.answer("w", id, text("hello"), now);
    assert!(queue.problem().is_some());
    for _ in 0..3 {
        queue.step(now, &mut fake);
    }
    assert_eq!(fake.sent.len(), 1, "nothing is read for nothing");
}

/// A queue over a picture and a document, with a worker for each.
fn with_documents() -> (Queue, Fake, Arc<MediaDb>, Instant) {
    let (mut queue, mut fake, db, now) = ready(0);
    fake.runs.insert("docs".into(), 1);
    queue.set_pick(
        WorkKind::Text,
        Some(Pick {
            loads: false,
            model: "docs".into(),
            worker: "docs".into(),
        }),
    );
    let both = Found {
        images: vec![image("/photos/a.png")],
        documents: vec![image("/photos/b.docx")],
        ..Found::default()
    };
    queue.pass(&both, &folders(), None).unwrap();
    queue.step(now, &mut fake);
    (queue, fake, db, now)
}

#[test]
fn a_document_is_read_while_a_picture_is_out() {
    let (mut queue, fake, db, now) = with_documents();
    let sent: Vec<_> = fake.sent.iter().map(|s| (s.1, s.3.as_str())).collect();
    assert_eq!(
        sent,
        [
            (WorkKind::Ocr, "/photos/a.png"),
            (WorkKind::Text, "/photos/b.docx")
        ]
    );
    let (id, _, document, _) = fake.sent[1].clone();
    let answer = Answer::Text {
        text: "Annual report".into(),
        cut: true,
        boxes: Vec::new(),
    };
    // Only the worker that has it is listened to.
    queue.answer("w", id, text("wrong"), now);
    queue.answer("docs", id, answer, now);
    assert_eq!(db.text(document).unwrap().unwrap().text, "Annual report");
    assert_eq!(db.counts().unwrap().cut, [0, 0, 0, 1]);
    assert!(queue.working());
}

#[test]
fn files_of_a_kind_nobody_reads_now_stay() {
    let (mut queue, _, db, _) = with_documents();
    queue.set_pick(WorkKind::Ocr, None);
    let end = queue.pass(&Found::default(), &folders(), None).unwrap();
    assert_eq!(end.removed, 1);
    assert!(db.id_of("/photos/a.png").unwrap().is_some());
    assert_eq!(db.id_of("/photos/b.docx").unwrap(), None);
}

#[test]
fn an_answer_about_a_file_that_changed_meanwhile_is_dropped() {
    for answer in [text("old"), Answer::Failed("broken".into())] {
        let (mut queue, mut fake, db, now) = ready(1);
        queue.step(now, &mut fake);
        let (id, _, image_id, _) = fake.sent.last().cloned().unwrap();
        let newer = Image {
            size: 11,
            ..image("/photos/0.png")
        };
        queue.pass(&found(&[newer]), &folders(), None).unwrap();
        queue.answer("w", id, answer, now);
        assert_eq!(db.work(image_id, Task::Ocr).unwrap().unwrap().tries, 0);
        queue.step(now, &mut fake);
        let (again, _, same, _) = fake.sent.last().cloned().unwrap();
        assert!(again != id && same == image_id);
        queue.answer("w", again, text("new"), now);
        assert_eq!(db.text(image_id).unwrap().unwrap().text, "new");
    }
}

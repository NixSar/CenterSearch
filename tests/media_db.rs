//! media-db with a real file: what the file holds, its format number, an
//! unreadable file, a killed process, and the measured speeds.

use std::io::Write as _;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::{Rng, large, large_test_dir, small, test_dir};
use media_db::crypt::Key;
use media_db::{
    CategoryScore, Cost, Error, FILE, Image, Kind, MediaDb, Secret, Started, TagRecord, Task,
    TextRecord, WorkState,
};

/// Argon2id with little memory, for the tests' speed.
const QUICK: Cost = Cost { kib: 64, passes: 1 };

fn store_secret() -> Secret {
    Secret::store(Key::new([7; 32]))
}

fn text(text: &str) -> TextRecord {
    TextRecord {
        model: "test-ocr".into(),
        text: text.into(),
        boxes: Vec::new(),
    }
}

fn add(db: &MediaDb, paths: &[String]) {
    let mut pass = db.pass();
    for (n, path) in paths.iter().enumerate() {
        let image = Image {
            path: path.clone(),
            size: 1000 + n as u64,
            modified: 1_700_000_000,
        };
        pass.see(&image).unwrap();
    }
    pass.finish(None).unwrap();
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

/// Prints past the test harness, so the numbers are in the output.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

#[test]
fn the_file_holds_nothing_of_a_record_unencrypted() {
    let dir = test_dir("media-plain");
    let path = "/Photos/SecretFolder/PassportScan.png".to_string();
    {
        let (db, started) = MediaDb::open(&dir).unwrap();
        assert_eq!(started, Started::New);
        db.init(&store_secret(), QUICK).unwrap();
        add(&db, std::slice::from_ref(&path));
        let id = db.id_of(&path).unwrap().unwrap();
        db.put_text(id, &text("Account Number UNIQUEWORD 12345"))
            .unwrap();
        let tags = TagRecord {
            model: "test-tagger".into(),
            categories: vec![CategoryScore {
                category: "MedicalPaper".into(),
                score: 0.9,
            }],
            description: "A Prescription On A Table".into(),
        };
        db.put_tags(id, &tags).unwrap();
        db.failed(id, Task::Faces, "ReasonWithAName").unwrap();
    }
    let bytes = std::fs::read(dir.join(FILE)).unwrap();
    for plain in [
        "PassportScan",
        "SecretFolder",
        "UNIQUEWORD",
        "Account Number",
        "MedicalPaper",
        "Prescription",
        "ReasonWithAName",
        "test-ocr",
    ] {
        assert!(!holds(&bytes, plain), "the file holds {plain}");
        let lower = plain.to_lowercase();
        assert!(!holds(&bytes, &lower), "the file holds {lower}");
    }

    let (db, started) = MediaDb::open(&dir).unwrap();
    assert_eq!(started, Started::Existing);
    assert!(db.locked());
    assert!(!db.unlock(&Secret::store(Key::new([8; 32]))).unwrap());
    assert!(db.unlock(&store_secret()).unwrap());
    let id = db.id_of(&path).unwrap().unwrap();
    assert_eq!(
        db.text(id).unwrap().unwrap().text,
        "Account Number UNIQUEWORD 12345"
    );
    assert_eq!(db.search_category("medicalpaper", 0.5).unwrap().len(), 1);
    let cancel = AtomicBool::new(false);
    let mut found = Vec::new();
    db.search_text("prescription", &cancel, 10, &mut |rows| found.extend(rows))
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, path);
}

#[test]
fn password_key_file_and_both_open_it_after_a_restart() {
    let dir = test_dir("media-secrets");
    let file = Rng::new(3).bytes(4096);
    let other_file = Rng::new(4).bytes(4096);
    let path = "/photos/a.png".to_string();
    {
        let (db, _) = MediaDb::open(&dir).unwrap();
        // The cost the service uses: 64 MB, three passes.
        db.init(&Secret::password("correct horse"), Cost::STANDARD)
            .unwrap();
        add(&db, std::slice::from_ref(&path));
        let id = db.id_of(&path).unwrap().unwrap();
        db.put_text(id, &text("kept through every change")).unwrap();
    }
    type Make<'a> = Box<dyn Fn() -> Secret + 'a>;
    let secrets: [(Kind, Make, Make); 3] = [
        (
            Kind::Password,
            Box::new(|| Secret::password("correct horse")),
            Box::new(|| Secret::password("wrong horse")),
        ),
        (
            Kind::KeyFile,
            Box::new(|| Secret::key_file(&file).unwrap()),
            Box::new(|| Secret::key_file(&other_file).unwrap()),
        ),
        (
            Kind::Both,
            Box::new(|| Secret::both("pw", &file).unwrap()),
            Box::new(|| Secret::both("pw", &other_file).unwrap()),
        ),
    ];
    for (n, (kind, right, wrong)) in secrets.iter().enumerate() {
        let (db, started) = MediaDb::open(&dir).unwrap();
        assert_eq!(started, Started::Existing);
        assert_eq!(db.protection().unwrap(), Some(*kind));
        assert!(!db.unlock(&wrong()).unwrap());
        assert!(!db.unlock(&store_secret()).unwrap());
        assert!(db.locked());
        assert!(db.unlock(&right()).unwrap());
        let id = db.id_of(&path).unwrap().unwrap();
        assert_eq!(
            db.text(id).unwrap().unwrap().text,
            "kept through every change"
        );
        if let Some((_, next, _)) = secrets.get(n + 1) {
            db.rewrap(&next(), QUICK).unwrap();
        }
    }
}

#[test]
fn a_higher_format_number_is_refused() {
    let dir = test_dir("media-newer");
    {
        let (db, _) = MediaDb::open(&dir).unwrap();
        db.init(&store_secret(), QUICK).unwrap();
    }
    {
        const META: redb::TableDefinition<&[u8], &[u8]> = redb::TableDefinition::new("meta");
        let db = redb::Database::create(dir.join(FILE)).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut meta = tx.open_table(META).unwrap();
            let newer = (media_db::FORMAT + 1).to_be_bytes();
            meta.insert(b"format".as_slice(), newer.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let before = std::fs::read(dir.join(FILE)).unwrap();
    let refused = MediaDb::open(&dir).err().unwrap();
    assert!(matches!(refused, Error::Newer), "{refused}");
    assert_eq!(
        refused.to_string(),
        "it was made by a newer version of CenterSearch"
    );
    // The file is left as it is.
    assert_eq!(std::fs::read(dir.join(FILE)).unwrap(), before);
    assert!(!dir.join("media.redb.bad").exists());
}

#[test]
fn a_file_of_random_bytes_is_set_aside_and_a_new_one_started() {
    let dir = test_dir("media-bad");
    let noise = Rng::new(9).bytes(64 * 1024);
    for round in 0..2 {
        std::fs::write(dir.join(FILE), &noise).unwrap();
        let (db, started) = MediaDb::open(&dir).unwrap();
        assert_eq!(started, Started::SetAside, "round {round}");
        assert_eq!(std::fs::read(dir.join("media.redb.bad")).unwrap(), noise);
        db.init(&store_secret(), QUICK).unwrap();
        add(&db, &["/photos/a.png".to_string()]);
        assert_eq!(db.counts().unwrap().images, 1);
    }
    let (db, started) = MediaDb::open(&dir).unwrap();
    assert_eq!(started, Started::Existing);
    assert!(db.unlock(&store_secret()).unwrap());
    assert_eq!(db.counts().unwrap().images, 1);
}

const KILL_IMAGES: usize = 1000;

fn kill_path(n: usize) -> String {
    format!("/photos/kill/image-{n}.png")
}

/// About 2 KB that only record `n` holds.
fn kill_text(n: usize) -> String {
    format!("record {n} of the kill test; ").repeat(64)
}

/// Run only by `a_process_killed_while_writing_leaves_whole_records`:
/// writes the text of 1,000 images, one after the other.
#[test]
#[ignore = "helper of the kill test"]
fn helper_write_texts() {
    let dir = small().join("media-kill");
    let go = dir.join("helper-go");
    if !go.exists() {
        return;
    }
    let (db, _) = MediaDb::open(&dir).unwrap();
    assert!(db.unlock(&store_secret()).unwrap());
    std::fs::write(dir.join("ready"), b"").unwrap();
    for n in 0..KILL_IMAGES {
        let id = db.id_of(&kill_path(n)).unwrap().unwrap();
        db.put_text(id, &text(&kill_text(n))).unwrap();
        // The service forces its changes to the disk as it goes.
        if n % 50 == 49 {
            db.flush().unwrap();
        }
    }
    while go.exists() {
        thread::sleep(Duration::from_millis(10));
    }
}

/// A started helper, killed when the starting test ends, even when it
/// fails.
struct Helper(std::process::Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_process_killed_while_writing_leaves_whole_records() {
    let exe = std::env::current_exe().unwrap();
    let mut most = 0;
    for delay_ms in [0, 10, 40, 120, 400] {
        let dir = test_dir("media-kill");
        {
            let (db, _) = MediaDb::open(&dir).unwrap();
            db.init(&store_secret(), QUICK).unwrap();
            let paths: Vec<String> = (0..KILL_IMAGES).map(kill_path).collect();
            add(&db, &paths);
        }
        std::fs::write(dir.join("helper-go"), b"").unwrap();
        let ready = dir.join("ready");
        let mut helper = Helper(
            Command::new(&exe)
                .args(["--ignored", "--exact", "helper_write_texts", "--nocapture"])
                .spawn()
                .unwrap(),
        );
        let waited = Instant::now();
        while !ready.exists() {
            if let Some(status) = helper.0.try_wait().unwrap() {
                panic!("helper ended before it got ready: {status}");
            }
            assert!(waited.elapsed() < Duration::from_secs(120));
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(delay_ms));
        drop(helper);

        let (db, started) = MediaDb::open(&dir).unwrap();
        assert_eq!(started, Started::Existing, "killed after {delay_ms} ms");
        assert!(db.unlock(&store_secret()).unwrap());
        let mut whole = 0;
        for n in 0..KILL_IMAGES {
            let id = db.id_of(&kill_path(n)).unwrap().unwrap();
            let state = db.work(id, Task::Ocr).unwrap().unwrap().state;
            match db.text(id).unwrap() {
                Some(record) => {
                    assert_eq!(record.text, kill_text(n), "record {n}");
                    assert_eq!(state, WorkState::Done);
                    whole += 1;
                }
                None => assert_eq!(state, WorkState::Waiting),
            }
        }
        let counts = db.counts().unwrap();
        assert_eq!(counts.images, KILL_IMAGES as u64);
        assert_eq!(counts.work[0][1], whole);
        // It goes on from there.
        let id = db.id_of(&kill_path(0)).unwrap().unwrap();
        db.put_text(id, &text("after the kill")).unwrap();
        assert_eq!(db.text(id).unwrap().unwrap().text, "after the kill");
        most = most.max(whole);
    }
    assert!(most > 0, "no kill came after a stored record");
}

/// About 1 KB of words.
fn words(rng: &mut Rng) -> String {
    const WORDS: [&str; 8] = [
        "invoice", "total", "street", "garden", "holiday", "número", "straße", "receipt",
    ];
    let mut out = String::with_capacity(1100);
    while out.len() < 1000 {
        out.push_str(WORDS[(rng.next_u64() % 8) as usize]);
        out.push_str(&format!(" {} ", rng.next_u64() % 100_000));
    }
    out
}

/// One speed test at a time: two would measure each other.
static ONE_SPEED_TEST: Mutex<()> = Mutex::new(());

fn speed(name: &str, count: usize, search_limit: Duration) {
    let _alone = ONE_SPEED_TEST.lock().unwrap_or_else(|e| e.into_inner());
    // The Windows test VM has no large test folder.
    let dir = if large().is_dir() {
        large_test_dir(name)
    } else {
        test_dir(name)
    };
    let (db, _) = MediaDb::open(&dir).unwrap();
    db.init(&store_secret(), QUICK).unwrap();
    let paths: Vec<String> = (0..count)
        .map(|n| format!("/photos/folder-{}/image-{n}.jpg", n / 1000))
        .collect();
    add(&db, &paths);
    assert_eq!(db.id_of(&paths[0]).unwrap(), Some(1));

    let mut rng = Rng::new(5);
    let mut storing = Duration::ZERO;
    let mut worst = Duration::ZERO;
    for n in 0..count {
        let mut record = text(&words(&mut rng));
        if n % (count / 5) == 7 {
            record.text.push_str(" Zanzibar Quay");
        }
        let one = Instant::now();
        db.put_text(n as u64 + 1, &record).unwrap();
        storing += one.elapsed();
        worst = worst.max(one.elapsed());
    }
    let each = storing / count as u32;

    // The search is measured with every change on the disk, as it is
    // while nothing is being read from images.
    db.flush().unwrap();
    let cancel = AtomicBool::new(false);
    let mut searches = Vec::new();
    for _ in 0..5 {
        let mut found = 0;
        let one = Instant::now();
        let finished = db
            .search_text("zanzibar quay", &cancel, 60, &mut |rows| {
                found += rows.len()
            })
            .unwrap();
        searches.push(one.elapsed());
        assert!(finished);
        assert_eq!(found, 5);
    }
    // The first search reads the file; the middle one of the five is
    // what a search takes.
    let first = searches[0];
    searches.sort();
    let middle = searches[2];
    let file_mb = std::fs::metadata(dir.join(FILE)).map_or(0, |m| m.len()) / (1024 * 1024);
    let one = Instant::now();
    assert!(db.tidy(&|| true).unwrap());
    let tidied = one.elapsed();
    let tidy_mb = std::fs::metadata(dir.join(FILE)).map_or(0, |m| m.len()) / (1024 * 1024);
    say(&format!(
        "media-db speed, {count} images of 1 KB: a file of {file_mb} MB, {tidy_mb} MB cleaned up in {} ms; text search {} ms (the first {} ms); storing one result {} us on average, {} ms at worst",
        tidied.as_millis(),
        middle.as_millis(),
        first.as_millis(),
        each.as_micros(),
        worst.as_millis()
    ));
    assert!(middle <= search_limit, "text search took {middle:?}");
    assert!(each < Duration::from_millis(5), "storing took {each:?}");
    assert!(file_mb <= 129, "the file is {file_mb} MB");
    // Less than the texts themselves.
    assert!(tidy_mb < count as u64 / 1000, "cleaned up, {tidy_mb} MB");
    // Nothing this large is left behind.
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Results stored one by one, as image work stores them, do not leave the
/// file many times larger than what it holds.
#[test]
fn the_file_stays_small_while_results_are_stored_one_by_one() {
    let dir = test_dir("media-size");
    let (db, _) = MediaDb::open(&dir).unwrap();
    db.init(&store_secret(), QUICK).unwrap();
    let paths: Vec<String> = (0..4000)
        .map(|n| format!("/photos/image-{n}.jpg"))
        .collect();
    add(&db, &paths);
    let mut rng = Rng::new(6);
    for n in 0..paths.len() {
        db.put_text(n as u64 + 1, &text(&words(&mut rng))).unwrap();
    }
    db.flush().unwrap();
    let file_mb = std::fs::metadata(dir.join(FILE)).unwrap().len() / (1024 * 1024);
    assert!(file_mb <= 33, "4,000 results of 1 KB take {file_mb} MB");
}

#[test]
fn speed_with_10_000_images() {
    speed("media-speed-10k", 10_000, Duration::from_millis(50));
}

#[test]
fn speed_with_100_000_images() {
    speed("media-speed-100k", 100_000, Duration::from_millis(500));
}

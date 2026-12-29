use core_protocol::Validate;
use media_db::{Cost, Image, MediaDb, Secret, TextRecord};
use query_engine::{Clock, parse};

use super::*;

fn terms(text: &str) -> Terms {
    fn utc(_: i64) -> i64 {
        0
    }
    let clock = Clock {
        now: 0,
        offset_at: &utc,
    };
    let query = parse(text, &clock).unwrap();
    Terms::of(query.text_terms().expect("the term asks for text"))
}

fn db(files: &[(&str, &str)]) -> MediaDb {
    let db = MediaDb::in_memory().unwrap();
    db.init(&Secret::password("pw"), Cost { kib: 64, passes: 1 })
        .unwrap();
    for (path, text) in files {
        let mut pass = db.pass();
        pass.see(&Image {
            path: (*path).into(),
            size: 1,
            modified: 1,
        })
        .unwrap();
        pass.finish(None).unwrap();
        let id = db.id_of(path).unwrap().unwrap();
        let record = TextRecord {
            model: "m".into(),
            text: (*text).into(),
            boxes: Vec::new(),
        };
        db.put_text(id, &record).unwrap();
    }
    db
}

fn found(db: &MediaDb, text: &str) -> Vec<String> {
    let mut paths = matching(db, &terms(text), &AtomicBool::new(false)).unwrap();
    paths.sort();
    paths
}

const FILES: &[(&str, &str)] = &[
    ("/a", "Reçu no. 2048\nde février"),
    ("/b", "recu 2048"),
    ("/c", "REÇU\n2048 payé"),
    ("/d", "Invoice number\n  2048"),
    ("/e", "nothing here"),
];

#[test]
fn plain_words_are_found_apart_whatever_the_case_and_the_accents() {
    let db = db(FILES);
    assert_eq!(found(&db, "recu"), ["/a", "/b", "/c"]);
    assert_eq!(found(&db, "REÇU"), ["/a", "/b", "/c"]);
    assert_eq!(found(&db, "2048 recu"), ["/a", "/b", "/c"]);
    assert_eq!(found(&db, "fevrier recu"), ["/a"]);
    assert_eq!(found(&db, "fevrier | invoice"), ["/a", "/d"]);
    assert_eq!(found(&db, "2048 !recu"), ["/d"]);
    assert!(found(&db, "recu invoice").is_empty());
}

#[test]
fn quotes_find_the_phrase_with_its_accents_and_case_counts_only_when_asked() {
    let db = db(FILES);
    assert_eq!(found(&db, "\"reçu\""), ["/a", "/c"]);
    assert_eq!(found(&db, "\"recu\""), ["/b"]);
    assert_eq!(found(&db, "case:\"reçu\""), Vec::<String>::new());
    assert_eq!(found(&db, "case:\"Reçu\""), ["/a"]);
    assert_eq!(found(&db, "case:recu"), ["/b"]);
    assert_eq!(found(&db, "case:RECU"), ["/c"]);
    // A phrase goes across a line break and several spaces.
    assert_eq!(found(&db, "\"invoice number 2048\""), ["/d"]);
    assert_eq!(found(&db, "\"reçu 2048\""), ["/c"]);
    assert_eq!(found(&db, "\"2048 recu\""), Vec::<String>::new());
    assert_eq!(found(&db, "2048 !\"reçu\""), ["/b", "/d"]);
}

#[test]
fn spaces_in_quotes_find_no_text() {
    let db = db(&[("a.png", "Invoice number 2048")]);
    assert_eq!(found(&db, "\"number 2048\""), ["a.png"]);
    assert!(found(&db, "\" \"").is_empty());
    assert!(found(&db, "\"   \"").is_empty());
}

#[test]
fn a_locked_store_gives_nothing() {
    let db = db(FILES);
    db.lock();
    assert!(matching(&db, &terms("recu"), &AtomicBool::new(false)).is_none());
}

fn shown(line: &MatchLine) -> String {
    let mut out = String::new();
    let mut at = 0;
    for &(start, end) in &line.bold {
        let (start, end) = (start as usize, end as usize);
        out.push_str(&line.text[at..start]);
        out.push('[');
        out.push_str(&line.text[start..end]);
        out.push(']');
        at = end;
    }
    out.push_str(&line.text[at..]);
    out
}

#[test]
fn the_matching_line_marks_what_was_found() {
    let line = |term: &str, text: &str| shown(&terms(term).line(text).unwrap());
    assert_eq!(
        line("recu", "Lyon\n  Reçu no. 2048\nfin"),
        "[Reçu] no. 2048"
    );
    assert_eq!(line("2048 recu", "Reçu no. 2048"), "[Reçu] no. [2048]");
    assert_eq!(
        line("\"no. 2048\"", "Reçu  no.   2048 x"),
        "Reçu  [no.   2048] x"
    );
    assert_eq!(line("re cu", "recus"), "[recu]s");
    assert_eq!(line("recu !fin", "recu"), "[recu]");
    // A phrase across a line break shows the first line with one of its
    // words.
    assert_eq!(
        line("\"number 2048\"", "Invoice number\n2048"),
        "Invoice [number]"
    );
    // A long line is cut around the first match.
    let long = format!("{} Reçu {}", "a".repeat(300), "b".repeat(300));
    let cut = terms("recu").line(&long).unwrap();
    assert!(cut.text.starts_with('…') && cut.text.ends_with('…'));
    assert_eq!(cut.text.chars().count(), SHOWN + 2);
    assert!(shown(&cut).contains("a [Reçu] b"));
    use core_protocol::Validate;
    cut.validate().unwrap();
    // More matches than a row carries.
    let many = terms("a").line(&"a ".repeat(70)).unwrap();
    assert_eq!(many.bold.len(), MAX_MATCH_PARTS);
    many.validate().unwrap();
}

#[test]
fn a_long_line_of_wide_characters_is_cut_to_what_a_message_holds() {
    let text = format!("{} 2048 {}", "𝔘".repeat(30), "𝔘".repeat(300));
    let line = terms("2048").line(&text).unwrap();
    assert!(line.validate().is_ok(), "{} bytes", line.text.len());
    assert!(line.text.len() <= MAX_MATCH_LINE);
    assert!(shown(&line).contains("[2048]"));
    assert!(line.text.ends_with('…'));
}

#[test]
fn an_accent_stored_as_its_own_character_is_found_and_marked() {
    let db = db(&[("/a", "Lyon\nRec\u{327}u no. 2048"), ("/b", "recu")]);
    assert_eq!(found(&db, "recu"), ["/a", "/b"]);
    assert_eq!(found(&db, "\"reçu\""), ["/a"]);
    assert_eq!(found(&db, "\"rec\u{327}u\""), ["/a"]);
    assert_eq!(found(&db, "case:\"Reçu\""), ["/a"]);
    let text = db.text(db.id_of("/a").unwrap().unwrap()).unwrap().unwrap();
    for term in ["recu", "\"reçu\"", "case:\"Rec\u{327}u\""] {
        let line = terms(term).line(&text.text).unwrap();
        assert_eq!(shown(&line), "[Reçu] no. 2048", "{term}");
    }
}

#[test]
fn a_cancelled_search_finds_nothing() {
    let db = db(FILES);
    let cancelled = AtomicBool::new(true);
    assert!(matching(&db, &terms("recu"), &cancelled).is_none());
    assert!(matching(&db, &terms("\"reçu\""), &cancelled).is_none());
}

#[test]
fn work_past_its_limit_is_cancelled_and_gives_nothing() {
    assert_eq!(within(Duration::from_secs(60), |_| Some(1)), Some(1));
    let start = std::time::Instant::now();
    let late = within(Duration::from_millis(50), |cancel| {
        while !cancel.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1));
        }
        Some(1)
    });
    assert_eq!(late, None);
    assert!(start.elapsed() < Duration::from_secs(10));
}

/// How long names and text take with 100,000 stored texts of about 1 KB.
/// Run in a release build; it prints the times.
#[test]
#[ignore = "measures"]
fn a_hundred_thousand_texts() {
    use std::time::Instant;
    const COUNT: usize = 100_000;
    let folder = &test_folders::small().join("text-search-times");
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).unwrap();
    let (db, _) = MediaDb::open(folder).unwrap();
    db.init(&Secret::password("pw"), Cost { kib: 64, passes: 1 })
        .unwrap();
    let path = |n: usize| format!("/scans/scan {n}.png");
    let mut pass = db.pass();
    for n in 0..COUNT {
        pass.see(&Image {
            path: path(n),
            size: 1,
            modified: 1,
        })
        .unwrap();
    }
    pass.finish(None).unwrap();
    let filler = "Lyon février payé montant total acheteur vendeur ".repeat(18);
    for n in 0..COUNT {
        let record = TextRecord {
            model: "m".into(),
            text: format!("Reçu no. {n}\n{filler}"),
            boxes: Vec::new(),
        };
        db.put_text(db.id_of(&path(n)).unwrap().unwrap(), &record)
            .unwrap();
    }
    db.flush().unwrap();
    let go = AtomicBool::new(false);
    for term in ["99999", "recu", "\"reçu no. 99999\"", "nowhere"] {
        let start = Instant::now();
        let files = matching(&db, &terms(term), &go).unwrap().len();
        println!("{term}: {files} files in {:?}", start.elapsed());
    }
    thread::scope(|scope| {
        let looking = scope.spawn(|| matching(&db, &terms("nowhere"), &go));
        thread::sleep(Duration::from_millis(5));
        let start = Instant::now();
        go.store(true, Ordering::Relaxed);
        assert!(looking.join().unwrap().is_none());
        println!("stopped {:?} after it was cancelled", start.elapsed());
    });
    drop(db);
    std::fs::remove_dir_all(folder).unwrap();
}

/// How long the same number of files takes to search by name.
#[test]
#[ignore = "measures"]
fn a_hundred_thousand_names() {
    use index_store::{Change, Index, NewEntry, VolumeId, VolumeInfo};
    let index = Index::new();
    let volume = VolumeId(1);
    index
        .add_volume(VolumeInfo {
            id: volume,
            root: "/scans".into(),
            separator: '/',
            label: "test".into(),
            root_key: 0,
        })
        .unwrap();
    let entries = (1..=100_000).map(|n| {
        Change::Upsert(NewEntry {
            key: n,
            parent: 0,
            name: format!("scan {n}.png"),
            size: 1,
            modified: 1,
            created: 1,
            is_dir: false,
            hidden: false,
            system: false,
        })
    });
    index.apply(volume, entries.collect()).unwrap();
    let clock = Clock {
        now: 0,
        offset_at: &|_| 0,
    };
    for term in ["99999", "scan"] {
        let query = parse(term, &clock).unwrap();
        let options = query_engine::Options {
            end: 200,
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let found = query_engine::search_with(&index, &query, &options, None);
        println!("{term}: {} names in {:?}", found.total, start.elapsed());
    }
}

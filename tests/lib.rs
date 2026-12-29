//! Shared helpers for the cross-module tests.

#[path = "ocr_flow.rs"]
pub mod ocr_flow;

use core_protocol::message::*;

/// Small repeatable random number source, so failures can be reproduced.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        // xorshift64
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
}

pub fn sample_query() -> TrayRequest {
    TrayRequest::Query(Query {
        id: 812,
        text: "invoice 2026".into(),
        filters: vec![Filter::Extension("pdf".into()), Filter::SizeAtLeast(1024)],
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Modified,
            descending: true,
        },
        rows: RowRange { start: 0, end: 60 },
        include_offline: false,
    })
}

/// A full screen of results: 60 rows with realistic names and folders.
pub fn sample_results() -> ServiceReply {
    let rows = (0..60)
        .map(|i| ResultRow {
            name: format!("invoice_2026_{i:02}.pdf"),
            folder: format!(r"C:\Users\user\Documents\Accounts\2026\Q{}", i % 4 + 1),
            size: 84_211 + i as u64,
            modified: Timestamp(1_773_479_520 + i as i64),
            created: Timestamp(1_770_000_000 + i as i64),
            is_dir: false,
            hidden: i % 7 == 0,
            system: false,
            cut: false,
            // Added in protocol version 10.
            offline: i % 5 == 0,
            open: RowOpen::Own,
            line: None,
        })
        .collect();
    ServiceReply::Results(Results {
        query: 812,
        source: Source::Local,
        total: 1342,
        first_row: 0,
        lines: false,
        text_comes: false,
        rows,
    })
}

pub fn sample_ocr() -> WorkerToService {
    WorkerToService::TextRead(TextRead {
        task: 5,
        image: 99_120,
        model: "test-ocr".into(),
        text: "Example Hotel, invoice 2214, total 312.40".into(),
        cut: true,
        boxes: vec![TextBox {
            x: 0.1,
            y: 0.2,
            width: 0.5,
            height: 0.05,
            text: "Example Hotel".into(),
            confidence: 0.98,
        }],
    })
}

pub fn sample_tagged() -> WorkerToService {
    WorkerToService::Tagged(Tagged {
        task: 6,
        image: 99_120,
        model: "test-tagger".into(),
        categories: vec![
            CategoryScore {
                category: "pets".into(),
                score: 0.97,
            },
            CategoryScore {
                category: "family".into(),
                score: 0.12,
            },
        ],
        description: Some("a dog on a sofa".into()),
    })
}

pub use test_folders::{large, small};

/// A fresh, empty folder for one test's files, under [`small`]. Tests
/// never use any other place.
pub fn test_dir(name: &str) -> std::path::PathBuf {
    fresh_dir(small(), name)
}

/// Like [`test_dir`], under [`large`].
pub fn large_test_dir(name: &str) -> std::path::PathBuf {
    fresh_dir(large(), name)
}

fn fresh_dir(base: &std::path::Path, name: &str) -> std::path::PathBuf {
    assert!(base.is_dir(), "test folder {} is missing", base.display());
    let dir = base.join(name);
    // Another program, such as a virus scanner, may hold a file for a moment.
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while dir.exists() {
        match std::fs::remove_dir_all(&dir) {
            Err(e) if std::time::Instant::now() > give_up => panic!("clear test folder: {e}"),
            _ => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    std::fs::create_dir_all(&dir).expect("create test folder");
    dir
}

const WORDS: &[&str] = &[
    "invoice",
    "report",
    "photo",
    "holiday",
    "budget",
    "draft",
    "final",
    "scan",
    "letter",
    "contract",
    "notes",
    "summary",
    "backup",
    "project",
    "design",
    "music",
    "video",
    "family",
    "garden",
    "receipt",
    "tax",
    "meeting",
    "plan",
    "travel",
    "school",
    "recipe",
    "manual",
    "readme",
    "config",
    "data",
    "export",
    "import",
    "archive",
    "screenshot",
    "camera",
    "phone",
    "\u{E9}lan",
    "\u{E9}pi",
    "\u{43C}\u{43E}\u{440}\u{435}",
    "caf\u{E9}",
    "\u{3B1}\u{3B8}\u{3B7}",
];

const EXTENSIONS: &[&str] = &[
    "pdf", "jpg", "png", "docx", "xlsx", "txt", "mp3", "mp4", "zip", "rs", "md", "json",
];

/// A made-up file tree for tests: about one folder in ten, up to 8 levels
/// deep, names from common words with mixed case and some non-English
/// letters. Keys start at 1; key 0 is the root.
pub fn synthetic_entries(count: usize, seed: u64) -> Vec<index_store::NewEntry> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(count);
    let mut folders: Vec<(u64, u32)> = vec![(0, 0)];
    for i in 0..count {
        let key = i as u64 + 1;
        let (parent, depth) = folders[(rng.next_u64() % folders.len() as u64) as usize];
        let is_dir = rng.next_u64().is_multiple_of(10) && depth < 8;
        let mut name = String::new();
        for w in 0..(1 + rng.next_u64() % 3) {
            if w > 0 {
                name.push(['_', ' ', '-'][(rng.next_u64() % 3) as usize]);
            }
            let word = WORDS[(rng.next_u64() % WORDS.len() as u64) as usize];
            if rng.next_u64().is_multiple_of(4) {
                name.push_str(&word.to_uppercase());
            } else {
                name.push_str(word);
            }
        }
        name.push_str(&format!("_{}", rng.next_u64() % 10_000));
        if !is_dir {
            name.push('.');
            name.push_str(EXTENSIONS[(rng.next_u64() % EXTENSIONS.len() as u64) as usize]);
        }
        if is_dir {
            folders.push((key, depth + 1));
        }
        out.push(index_store::NewEntry {
            key,
            parent,
            name,
            size: if is_dir {
                0
            } else {
                rng.next_u64() % 50_000_000
            },
            modified: 1_600_000_000 + (rng.next_u64() % 200_000_000) as i64,
            created: 1_500_000_000 + (rng.next_u64() % 100_000_000) as i64,
            is_dir,
            hidden: rng.next_u64().is_multiple_of(50),
            system: false,
        });
    }
    out
}

/// Names in many alphabets, each with a part of it typed as people do:
/// (name, part). Two are held the way a Mac writes them, accents apart.
pub const ALPHABETS: &[(&str, &str)] = &[
    ("Résumé Žluťoučký.txt", "žluť"),
    ("Straße Øresund İzmir.txt", "øre"),
    ("Việt Nam.txt", "việt"),
    ("Счёт Ёлка.txt", "ёлка"),
    ("Подвійний їжак.txt", "їжак"),
    ("Ελληνικά Άλφα.txt", "άλφα"),
    ("Հայերեն Տուն.txt", "տուն"),
    ("ქართული სახლი.txt", "სახლი"),
    ("חשבונית מספר.txt", "מספר"),
    ("فاتورة رقم ٢٠٤٨.txt", "رقم"),
    ("فارسی گزارش.txt", "گزارش"),
    ("हिन्दी चालान.txt", "चालान"),
    ("বাংলা চালান.txt", "চালান"),
    ("தமிழ் ரசீது.txt", "ரசீது"),
    ("ภาษาไทย ใบเสร็จ.txt", "ใบเสร็จ"),
    ("中文发票.txt", "发票"),
    ("日本語ガイド ひらがな.txt", "ガイド"),
    ("한국어 영수증.txt", "영수증"),
    ("አማርኛ ደረሰኝ.txt", "ደረሰኝ"),
    ("𠮷野家 😀.txt", "𠮷野"),
    ("Mac Rec\u{327}u.txt", "reçu"),
    (
        "Mac \u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.txt",
        "한글",
    ),
];
